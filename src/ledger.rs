//! A locked, fixed-length local journal. D is durable before a POST, Z before
//! publication. A missing Z survives both cancellation and process death.
use super::{policy, wire::VerifiedAnswer, Checker, Decision, Failure};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

const INVALID: &str = "invalid ledger, check permissions, model, budget and journal";
const UNAVAILABLE: &str =
    "cannot open private ledger, check RR_LEDGER or create a new ledger with 'rr init'";

struct Exclusive(File);

impl Drop for Exclusive {
    fn drop(&mut self) {
        // A concurrent fork can briefly inherit the open file description.
        // Release explicitly so a clean restart need not wait for its exec.
        let _ = self.0.unlock();
    }
}

impl Exclusive {
    fn acquire(file: File) -> Result<Self, &'static str> {
        file.try_lock()
            .map_err(|_| "cannot lock ledger, check for another gateway")?;
        Ok(Self(file))
    }
}

pub(super) struct Ledger {
    locked: Exclusive,
    path: PathBuf,
    image: Vec<u8>,
    next: usize,
    remaining: u32,
    halted: bool,
}

/// Only a successful, durable debit creates a permit. It cannot outlive its lock.
pub(super) struct Pending<'a>(&'a mut Ledger);

impl Pending<'_> {
    pub(super) fn settle(self, answer: VerifiedAnswer) -> Result<serde_json::Value, Failure> {
        self.0.record(b'Z')?;
        Ok(answer.into_json())
    }
}

#[cfg(unix)]
pub(super) fn private_dir(path: &Path) -> io::Result<&Path> {
    use std::os::unix::fs::MetadataExt;
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let dir = fs::symlink_metadata(parent)?;
    if !path.is_absolute()
        || path.file_name().is_none()
        || !dir.is_dir()
        || dir.mode() & 0o7777 != 0o700
        || fs::canonicalize(parent)? != parent
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(parent)
}

#[cfg(unix)]
pub(super) fn check_file(path: &Path, open: Option<&File>) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let dir = private_dir(path)?;
    let entry = fs::symlink_metadata(path)?;
    if !entry.is_file()
        || entry.mode() & 0o7777 != 0o600
        || entry.nlink() != 1
        || entry.uid() != fs::metadata(dir)?.uid()
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    if let Some(file) = open {
        let held = file.metadata()?;
        if (entry.dev(), entry.ino()) != (held.dev(), held.ino()) {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    Ok(())
}

// Refuse to open a ledger when Unix ownership and mode checks are unavailable.
#[cfg(not(unix))]
pub(super) fn private_dir(_: &Path) -> io::Result<&Path> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(unix))]
pub(super) fn check_file(_: &Path, _: Option<&File>) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Operator-owned files follow the same permissions and identity rules as a ledger.
pub(super) fn read_private(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    check_file(path, None)?;
    let file = File::open(path)?;
    check_file(path, Some(&file))?;
    let mut bytes = Vec::new();
    (&file).take(max + 1).read_to_end(&mut bytes)?;
    check_file(path, Some(&file))?;
    if bytes.is_empty() || bytes.len() as u64 > max {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

impl Ledger {
    pub(super) fn init(path: &Path, model: &str, limit: u32) -> Result<(), &'static str> {
        Self::acquire(path, model, limit, true).map(drop)
    }

    pub(super) fn open(path: &Path, model: &str, limit: u32) -> Result<Self, &'static str> {
        Self::acquire(path, model, limit, false)
    }

    fn acquire(path: &Path, model: &str, limit: u32, create: bool) -> Result<Self, &'static str> {
        super::validate_budget(model, limit)?;
        let parent = private_dir(path)
            .map_err(|_| "ledger requires an absolute path in a private 0700 directory on Unix")?;
        if !create {
            check_file(path, None).map_err(|_| UNAVAILABLE)?;
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(create);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(path).map_err(|_| {
            if create {
                "cannot create ledger, existing files are never reset"
            } else {
                UNAVAILABLE
            }
        })?;
        let mut locked = Exclusive::acquire(file)?;
        let file = &mut locked.0;
        check_file(path, Some(file)).map_err(|_| INVALID)?;
        let header = format!("HK1 {limit} {model}\n");
        // Two positions per attempt, at most 512 bytes. Truncation, including
        // loss of a complete D/Z pair, changes the expected file length.
        let mut image = vec![b'.'; header.len() + 2 * limit as usize];
        if create {
            image[..header.len()].copy_from_slice(header.as_bytes());
            file.write_all(&image)
                .and_then(|_| file.sync_all())
                .and_then(|_| File::open(parent)?.sync_all())
                .map_err(|_| "cannot persist new ledger")?;
        }
        file.rewind()
            .and_then(|_| file.read_exact(&mut image))
            .map_err(|_| INVALID)?;
        if !image.starts_with(header.as_bytes())
            || file.metadata().map_err(|_| INVALID)?.len() != image.len() as u64
        {
            return Err(INVALID);
        }

        let events = &image[header.len()..];
        let (valid, remaining, halted) = policy::replay(limit, events);
        if !valid {
            return Err(INVALID);
        }
        let next = header.len() + events.iter().take_while(|&&b| b != b'.').count();
        Ok(Self {
            locked,
            path: path.into(),
            image,
            next,
            remaining,
            halted,
        })
    }

    /// Compare the actual locked journal with the checked replay, including all padding.
    /// Derive the expected end of the prefix from the whole Rust result. An earlier
    /// pending debit or a gap in one fragment cannot be hidden by a later fragment.
    pub(super) async fn audit(&self, checker: &Checker) -> Result<(), &'static str> {
        let mut bytes = self.image.splitn(2, |b| *b == b'\n');
        let events = bytes.nth(1).ok_or(INVALID)?;
        let mut used = events
            .len()
            .checked_sub(2 * self.remaining as usize + usize::from(self.halted))
            .ok_or(INVALID)?;
        let decisions = events
            .chunks(60)
            .map(|chunk| {
                let n = chunk.len().min(used);
                used -= n;
                Decision::fragment(chunk, n)
            })
            .collect::<Vec<_>>();
        checker
            .verify(&decisions)
            .await
            .map_err(|_| "Rattle ledger replay failed")
    }

    pub(super) fn remaining(&self) -> u32 {
        self.remaining
    }

    pub(super) fn halted(&self) -> bool {
        self.halted
    }

    pub(super) fn state(&self) -> &'static str {
        if self.halted {
            "review"
        } else if self.remaining == 0 {
            "exhausted"
        } else {
            "ready"
        }
    }

    /// Report only a reopened, validated journal under its exclusive lock.
    /// An ordinal identifies a journal position. Several clients can share the ledger.
    pub(super) fn status(&self, model: &str, limit: u32) -> serde_json::Value {
        let debited = limit - self.remaining;
        serde_json::json!({"model": model, "limit": limit, "state": self.state(),
            "remaining": self.remaining, "debited": debited,
            "settled": debited - u32::from(self.halted), "pending": self.halted,
            "pending_ordinal": self.halted.then_some(debited)})
    }

    pub(super) fn ready(&self) -> Result<(), Failure> {
        if self.halted {
            Err(Failure::Halted)
        } else if self.remaining == 0 {
            Err(Failure::Exhausted)
        } else {
            Ok(())
        }
    }

    /// Refuse even a public catalog lookup if storage has changed. The write
    /// path checks again because the lookup might have taken several seconds.
    pub(super) fn preflight(&mut self) -> Result<(), Failure> {
        self.ready()?;
        self.check_snapshot().map_err(|_| {
            self.halted = true;
            Failure::Journal
        })
    }

    pub(super) fn begin(
        &mut self,
        tokens: u32,
        exact: bool,
        priced: bool,
    ) -> Result<Pending<'_>, Failure> {
        self.ready()?;
        let (admit, left) = policy::reserve(self.remaining, tokens, exact, priced, self.halted);
        if !admit {
            return Err(Failure::Price);
        }
        self.record(b'D')?;
        if self.remaining != left || !self.halted {
            self.halted = true;
            return Err(Failure::Journal);
        }
        Ok(Pending(self))
    }

    fn record(&mut self, event: u8) -> Result<(), Failure> {
        let (legal, remaining, pending) = policy::step(self.remaining, self.halted, event);
        // Any I/O failure must block this process, even when no byte was written.
        self.halted = true;
        if !legal || self.image.get(self.next) != Some(&b'.') {
            return Err(Failure::Journal);
        }
        self.persist(event).map_err(|_| Failure::Journal)?;
        self.next += 1;
        self.remaining = remaining;
        self.halted = pending;
        Ok(())
    }

    fn persist(&mut self, event: u8) -> io::Result<()> {
        self.check_snapshot()?;
        self.locked.0.seek(SeekFrom::Start(self.next as u64))?;
        self.locked.0.write_all(&[event])?;
        self.locked.0.sync_all()?;
        self.image[self.next] = event;
        self.check_snapshot()
    }

    fn check_snapshot(&mut self) -> io::Result<()> {
        check_file(&self.path, Some(&self.locked.0))?;
        let mut bytes = vec![0; self.image.len()];
        self.locked.0.rewind()?;
        self.locked.0.read_exact(&mut bytes)?;
        if bytes != self.image || self.locked.0.metadata()?.len() != self.image.len() as u64 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }
}

// A fork can retain a copy of the file description until exec closes it.
// Model the same lifetime deterministically without forking a test thread.
#[cfg(all(test, unix))]
#[test]
fn lock_ends_before_an_inherited_descriptor_closes() {
    let path = std::env::temp_dir().join(format!("hk-lock-{}", std::process::id()));
    let first = File::create_new(&path).unwrap();
    let second = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    fs::remove_file(&path).unwrap();
    let held = Exclusive::acquire(first).unwrap();
    let inherited = held.0.try_clone().unwrap();
    assert!(second.try_lock().is_err());
    drop(held);
    second.try_lock().unwrap();
    drop(inherited);
}
