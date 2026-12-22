use super::*;
use std::{
    fs,
    os::unix::fs::{symlink, DirBuilderExt, PermissionsExt},
    sync::atomic::{AtomicUsize, Ordering},
};

pub(super) struct TestLedger {
    pub(super) path: PathBuf,
    owner: bool,
}

impl TestLedger {
    pub(super) fn new() -> Self {
        static ID: AtomicUsize = AtomicUsize::new(0);
        let dir = env::temp_dir().canonicalize().unwrap().join(format!(
            "hk-ledger-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        Self {
            path: dir.join("budget"),
            owner: true,
        }
    }

    pub(super) fn borrowed(path: PathBuf) -> Self {
        Self { path, owner: false }
    }

    pub(super) fn read(&self) -> String {
        fs::read_to_string(&self.path).unwrap()
    }
}

impl Drop for TestLedger {
    fn drop(&mut self) {
        if self.owner {
            fs::remove_dir_all(self.path.parent().unwrap()).unwrap();
        }
    }
}

#[test]
fn no_auto_creation_reset_budget_change_or_concurrent_writer() {
    let j = TestLedger::new();
    assert!(Ledger::open(&j.path, MODEL, 4).is_err());
    assert!(!j.path.exists());
    assert!(Ledger::init(&j.path, "bad", 4).is_err());
    assert!(Ledger::init(&j.path, MODEL, 0).is_err());
    assert!(Ledger::init(&j.path, MODEL, 257).is_err());
    Ledger::init(&j.path, MODEL, 4).unwrap();
    assert_eq!(j.read(), format!("HK1 4 {MODEL}\n........"));
    assert!(Ledger::open(&j.path, MODEL, 5).is_err());
    assert!(Ledger::open(&j.path, "vendor/another:free", 4).is_err());
    let mut live = Ledger::open(&j.path, MODEL, 4).unwrap();
    assert!(Ledger::open(&j.path, MODEL, 4).is_err());
    assert!(live.begin(0, true, true).is_err());
    assert!(live.begin(1, true, false).is_err());
    assert!(live.begin(1, false, true).is_err());
    assert_eq!(j.read(), format!("HK1 4 {MODEL}\n........"));
    assert!(live.begin(1, true, true).is_ok());
    drop(live);
    assert!(Ledger::init(&j.path, MODEL, 4).is_err());
    assert_eq!(j.read(), format!("HK1 4 {MODEL}\nD......."));
    let mut resumed = Ledger::open(&j.path, MODEL, 4).unwrap();
    assert!(resumed.halted());
    assert_eq!(resumed.remaining(), 3);
    assert!(matches!(resumed.begin(1, true, true), Err(Failure::Halted)));
}

#[test]
fn completed_attempts_survive_restarts_without_a_refund() {
    let j = TestLedger::new();
    Ledger::init(&j.path, MODEL, 2).unwrap();
    for expected in [2, 1] {
        let mut ledger = Ledger::open(&j.path, MODEL, 2).unwrap();
        assert_eq!(ledger.remaining(), expected);
        assert!(!ledger.halted());
        let permit = ledger.begin(32, true, true).ok().unwrap();
        let receipt = wire::verified_answer(answer().to_string().as_bytes(), MODEL, 32).unwrap();
        let output = permit.settle(receipt).ok().unwrap();
        assert_eq!(output["usage"], answer()["usage"]);
        assert!(!ledger.halted());
        assert_eq!(ledger.remaining(), expected - 1);
    }
    let mut ledger = Ledger::open(&j.path, MODEL, 2).unwrap();
    assert!(matches!(
        ledger.begin(1, true, true),
        Err(Failure::Exhausted)
    ));
    assert_eq!(j.read(), format!("HK1 2 {MODEL}\nDZDZ"));
}

#[test]
fn malformed_incomplete_or_overspent_journals_cannot_dispatch() {
    let j = TestLedger::new();
    Ledger::init(&j.path, MODEL, 2).unwrap();
    for text in [
        "",
        "....",
        "HK1",
        "HK1 2 vendor/sample:free\n",
        "HK1 2 vendor/sample:free\nDZDZ\n",
    ] {
        fs::write(&j.path, text).unwrap();
        assert!(Ledger::open(&j.path, MODEL, 2).is_err());
    }
    for events in [
        "", "DZ", "Z...", "DD..", "DZZ.", "D?D.", ".D..", "D..Z", "DZDZD", "DZDZDZ", "DZD\0",
    ] {
        fs::write(&j.path, format!("HK1 2 {MODEL}\n{events}")).unwrap();
        assert!(Ledger::open(&j.path, MODEL, 2).is_err(), "{events:?}");
    }
}

#[test]
fn reject_links_and_public_storage() {
    let j = TestLedger::new();
    let dir = j.path.parent().unwrap();
    let link = j.path.with_extension("link");
    let chmod =
        |path: &Path, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    chmod(dir, 0o755);
    assert!(Ledger::init(&j.path, MODEL, 1).is_err());
    chmod(dir, 0o700);
    Ledger::init(&j.path, MODEL, 1).unwrap();
    assert_eq!(
        fs::metadata(&j.path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    symlink(&j.path, &link).unwrap();
    assert!(Ledger::open(&link, MODEL, 1).is_err());
    assert!(Ledger::init(&link, MODEL, 1).is_err());
    fs::remove_file(&link).unwrap();
    symlink(dir, &link).unwrap();
    assert!(Ledger::open(&link.join("budget"), MODEL, 1).is_err());
    fs::remove_file(&link).unwrap();
    fs::hard_link(&j.path, &link).unwrap();
    assert!(Ledger::open(&j.path, MODEL, 1).is_err());
    fs::remove_file(&link).unwrap();
    chmod(&j.path, 0o640);
    assert!(Ledger::open(&j.path, MODEL, 1).is_err());
}

#[test]
fn maximum_ledger_reopens_at_every_possible_valid_prefix() {
    let j = TestLedger::new();
    Ledger::init(&j.path, MODEL, 256).unwrap();
    let mut image = format!("HK1 256 {MODEL}\n").into_bytes();
    let start = image.len();
    image.resize(start + 512, b'.');
    for used in 0..=512 {
        if used > 0 {
            let slot = start + used - 1;
            image[slot] = b'?';
            fs::write(&j.path, &image).unwrap();
            assert!(Ledger::open(&j.path, MODEL, 256).is_err(), "slot {slot}");
            image[slot] = if used % 2 == 1 { b'D' } else { b'Z' };
        }
        fs::write(&j.path, &image).unwrap();
        let ledger = Ledger::open(&j.path, MODEL, 256).unwrap();
        assert_eq!(ledger.halted(), used % 2 == 1);
        assert_eq!(ledger.remaining(), 256 - (used as u32).div_ceil(2));
        assert_eq!(ledger.ready().is_ok(), used % 2 == 0 && used < 512);
    }
}
