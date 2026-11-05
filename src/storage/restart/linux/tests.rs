use super::*;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn fixture() -> PathBuf {
    let mut nonce = [0; 8];
    getrandom::fill(&mut nonce).unwrap();
    std::env::temp_dir().join(format!(
        "bilistream-lock-exec-{:x}",
        u64::from_ne_bytes(nonce)
    ))
}

#[test]
fn exported_lock_uses_same_description_and_rejects_wrong_inode() {
    let root = fixture();
    let data = root.join("data");
    let store = Store::open(data.clone(), root.join("key")).unwrap();
    let inherited = store.export_restart_lock().unwrap();
    assert!(
        inherited.try_lock().is_ok(),
        "same OFD must retain exclusive lock"
    );
    let competing = File::options()
        .read(true)
        .write(true)
        .open(data.join("instance.lock"))
        .unwrap();
    assert!(competing.try_lock().is_err());
    assert!(
        validate(&competing, &data).is_ok(),
        "identity alone is not a lock bypass"
    );
    let other = super::super::super::paths::create_private(&root.join("wrong")).unwrap();
    assert!(validate(&other, &data).is_err());
    drop(inherited);
    assert!(
        competing.try_lock().is_err(),
        "closing duplicate must not unlock Store"
    );
    drop(store);
    assert!(competing.try_lock().is_ok());
    drop(competing);
    let _ = fs::remove_dir_all(root);
}

const MODE: &str = "BILISTREAM_LOCK_EXEC_TEST_MODE";
const ROOT: &str = "BILISTREAM_LOCK_EXEC_TEST_ROOT";
const FD: &str = "BILISTREAM_LOCK_EXEC_TEST_FD";
const FIXTURE: &str = "storage::restart::linux::tests::inherited_lock_process";

#[test]
#[ignore = "self-exec fixture; invoked by installation_lock_remains_exclusive_through_exec"]
fn inherited_lock_process() {
    let Ok(mode) = std::env::var(MODE) else {
        return;
    };
    let root = PathBuf::from(std::env::var_os(ROOT).unwrap());
    let data = root.join("data");
    if mode == "before" {
        let store = Store::open(data.clone(), root.join("key")).unwrap();
        let inherited = store.export_restart_lock().unwrap();
        let fd = inherited.as_raw_fd();
        // SAFETY: the fixture owns this live fd and intentionally passes only it across exec.
        assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFD, 0) }, 0);
        fs::write(root.join("ready"), b"ready").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !root.join("go").exists() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let error = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", FIXTURE, "--ignored", "--nocapture"])
            .env(MODE, "after")
            .env(FD, fd.to_string())
            .exec();
        panic!("exec failed: {error}");
    } else {
        assert_eq!(mode, "after");
        let fd: i32 = std::env::var(FD).unwrap().parse().unwrap();
        // SAFETY: the previous image supplied this owned fd exactly once.
        let inherited = unsafe { File::from_raw_fd(fd) };
        install_restart_lock(inherited, data.clone()).unwrap();
        let store = Store::open(data, root.join("key")).unwrap();
        store.write("adopted", serde_json::json!(true)).unwrap();
        fs::write(root.join("adopted"), b"adopted").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !root.join("stop").exists() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[test]
fn installation_lock_remains_exclusive_through_exec() {
    let root = fixture();
    fs::create_dir_all(&root).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", FIXTURE, "--ignored", "--nocapture"])
        .env(MODE, "before")
        .env(ROOT, &root)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let outcome = || {
        let deadline = Instant::now() + Duration::from_secs(8);
        while !root.join("ready").exists() {
            assert!(child.try_wait().unwrap().is_none());
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let competing = File::options()
            .read(true)
            .write(true)
            .open(root.join("data/instance.lock"))
            .unwrap();
        fs::write(root.join("go"), b"go").unwrap();
        let mut checked = 0;
        while !root.join("adopted").exists() {
            assert!(
                competing.try_lock().is_err(),
                "installation lock was released during exec"
            );
            checked += 1;
            assert!(child.try_wait().unwrap().is_none());
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(checked > 0);
        assert!(competing.try_lock().is_err());
        fs::write(root.join("stop"), b"stop").unwrap();
        assert!(child.wait().unwrap().success());
        assert!(competing.try_lock().is_ok());
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(outcome));
    let _ = child.kill();
    let _ = child.wait();
    let _ = fs::remove_dir_all(root);
    if let Err(panic) = result {
        std::panic::resume_unwind(panic)
    }
}
