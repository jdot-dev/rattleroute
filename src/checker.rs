//! Optional, independent Rattle veto. No strings from the prompt, secrets,
//! model IDs or provider errors are ever passed to this executable.
use crate::policy;
use std::{env, fs::File, io, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};

const INVALID: &str = "expected a pinned, executable Rattle policy on x86-64 Linux";
const MISSING: &str = "set RR_RATTLE and RR_RATTLE_SHA256 together";

pub(super) struct Checker {
    program: File,
    sha256: String,
}

/// Numeric input and the Rust result, using the comparison program's fixed protocol.
pub(super) struct Decision([u8; 64], [u8; 6]);

impl Decision {
    fn new(op: u8, flags: &[bool], words: &[u64], (ok, n, pending): (bool, u32, bool)) -> Self {
        let mut frame = [0; 64];
        frame[0] = op;
        for (i, flag) in flags.iter().enumerate() {
            frame[1] |= u8::from(*flag) << i;
        }
        for (slot, value) in frame[8..].as_chunks_mut::<8>().0.iter_mut().zip(words) {
            slot.copy_from_slice(&value.to_le_bytes());
        }
        let [a, b, c, d] = n.to_le_bytes();
        Self(frame, [ok.into(), a, b, c, d, pending.into()])
    }

    pub(super) fn allocation(left: u32, requested: u32, result: (bool, u32)) -> Self {
        Self::new(
            b'A',
            &[],
            &[left.into(), requested.into()],
            (result.0, result.1, false),
        )
    }

    pub(super) fn window(remaining: u32, available: u32, window: u32) -> Self {
        Self::new(
            b'H',
            &[],
            &[remaining.into(), available.into()],
            (window > 0, window, false),
        )
    }

    pub(super) fn ordinal(expected: u32, actual: u32, same_epoch: bool, accepted: bool) -> Self {
        Self::new(
            b'O',
            &[same_epoch],
            &[expected.into(), actual.into()],
            (accepted, 0, false),
        )
    }

    pub(super) fn grant(now: u64, expires: u64, unchanged: bool, active: bool) -> Self {
        Self::new(b'T', &[unchanged], &[now, expires], (active, 0, false))
    }

    pub(super) fn dispatch(remaining: u32, tokens: u32, flags: [bool; 5]) -> (bool, Self) {
        let [exact, priced, halted, fresh, leased] = flags;
        let (ok, left) = policy::authorize(remaining, tokens, exact, priced, halted, fresh, leased);
        (
            ok,
            Self::new(
                b'G',
                &flags,
                &[remaining.into(), tokens.into()],
                (ok, left, false),
            ),
        )
    }

    pub(super) fn journal(remaining: u32, pending: bool, event: u8) -> Self {
        let mut d = Self::new(
            b'S',
            &[pending],
            &[remaining.into()],
            policy::step(remaining, pending, event),
        );
        d.0[3] = event;
        d
    }

    // Each frame holds up to thirty whole attempt positions. Starting a new frame
    // idle is sound only at an even boundary, with a single expected global prefix.
    pub(super) fn fragment(bytes: &[u8], used: usize) -> Self {
        let remaining = ((bytes.len() - used) / 2) as u32;
        let mut d = Self::new(b'J', &[], &[], (true, remaining, used % 2 == 1));
        d.0[2] = bytes.len() as u8;
        d.0[3] = (bytes.len() / 2) as u8;
        d.0[4..4 + bytes.len()].copy_from_slice(bytes);
        d
    }

    pub(super) fn usage(words: [u64; 6], ok: bool) -> Self {
        Self::new(b'B', &[], &words, (ok, 0, false))
    }

    pub(super) fn release(cost: &[u8], flags: [bool; 4]) -> Option<Self> {
        // An unusually long literal is outside the protocol. Withhold it in
        // checked mode instead of sending a truncated decimal or skipping it.
        if cost.len() > 60 {
            return None;
        }
        let mut d = Self::new(b'L', &flags, &[], (true, 0, false));
        d.0[2] = cost.len() as u8;
        d.0[4..4 + cost.len()].copy_from_slice(cost);
        Some(d)
    }
}

impl Checker {
    pub(super) async fn configured() -> Result<Option<Self>, &'static str> {
        match (env::var_os("RR_RATTLE"), env::var_os("RR_RATTLE_SHA256")) {
            (None, None) => Ok(None),
            (Some(path), Some(hash)) => {
                let checker = Self::open(Path::new(&path), hash.to_str().ok_or(INVALID)?)?;
                // Detect wrong artifacts and protocol revisions before binding.
                let (_, allow) = Decision::dispatch(3, 32, [true, true, false, true, true]);
                let (_, deny) = Decision::dispatch(3, 32, [true, false, false, true, true]);
                checker
                    .verify(&[
                        allow,
                        deny,
                        Decision::allocation(4, 1, (true, 3)),
                        Decision::window(12, 9, 4),
                        Decision::ordinal(2, 1, true, false),
                        Decision::grant(8, 8, true, false),
                        Decision::journal(3, false, b'D'),
                        Decision::usage([4, 1, 5, 32, 0, 0], true),
                        Decision::release(b"0.00", [true, false, true, true]).ok_or(INVALID)?,
                        Decision::journal(2, true, b'Z'),
                    ])
                    .await
                    .map_err(|_| INVALID)?;
                Ok(Some(checker))
            }
            _ => Err(MISSING),
        }
    }

    pub(super) fn open(path: &Path, hash: &str) -> Result<Self, &'static str> {
        if !path.is_absolute()
            || path.canonicalize().ok().as_deref() != Some(path)
            || !path.is_file()
            || hash.len() != 64
        {
            return Err(INVALID);
        }
        let program = File::open(path).map_err(|_| INVALID)?;
        let candidate = Self {
            program,
            sha256: hash.into(),
        };
        candidate.executable().map_err(|_| INVALID)?;
        Ok(candidate)
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn executable(&self) -> io::Result<String> {
        use sha2::{Digest, Sha256};
        use std::os::{
            fd::AsRawFd,
            unix::fs::{FileExt, PermissionsExt},
        };
        let metadata = self.program.metadata()?;
        let mode = metadata.permissions().mode();
        if !metadata.is_file()
            || mode & 0o6022 != 0
            || mode & 0o100 == 0
            || !(4..=4_194_304).contains(&metadata.len())
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut data = vec![0; metadata.len() as usize];
        self.program.read_exact_at(&mut data, 0)?;
        if !data.starts_with(b"\x7fELF") || format!("{:x}", Sha256::digest(&data)) != self.sha256 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // Retain the original open file across exec, even if its path is replaced.
        Ok(format!("/proc/self/fd/{}", self.program.as_raw_fd()))
    }

    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    fn executable(&self) -> io::Result<String> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) async fn verify(&self, decisions: &[Decision]) -> io::Result<()> {
        let binary = self.executable()?;
        timeout(Duration::from_secs(2), async {
            let mut child = Command::new(binary)
                .env_clear()
                .current_dir("/")
                .kill_on_drop(true)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?;
            let mut input = child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
            let mut output = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
            for decision in decisions {
                input.write_all(&decision.0).await?;
            }
            drop(input);
            for decision in decisions {
                let mut bytes = [0u8; 6];
                output.read_exact(&mut bytes).await?;
                if bytes != decision.1 {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            }
            if output.read(&mut [0]).await? != 0 || !child.wait().await?.success() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(())
        })
        .await
        .map_err(|_| io::ErrorKind::TimedOut)?
    }
}
