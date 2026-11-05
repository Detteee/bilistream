use super::*;
use serde_json::json;
use std::path::PathBuf;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let mut nonce = [0; 8];
        getrandom::fill(&mut nonce).unwrap();
        Self(std::env::temp_dir().join(format!(
            "bilistream-store-restart-{:x}",
            u64::from_ne_bytes(nonce)
        )))
    }
    fn open(&self) -> Arc<Store> {
        Store::open(self.0.join("data"), self.0.join("key")).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn pause_drains_accepted_transaction_and_refuses_new_writes_until_drop() {
    let fixture = Fixture::new();
    let store = fixture.open();
    let (entered, started) = mpsc::sync_channel(1);
    let (release, released) = mpsc::sync_channel(1);
    let writing = store.clone();
    let writer = std::thread::spawn(move || {
        writing.transaction(move |tx| {
            tx.write("pair", json!({"first":1,"second":1}))?;
            entered.send(()).unwrap();
            released.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(())
        })
    });
    started.recv_timeout(Duration::from_secs(2)).unwrap();
    let pausing = store.clone();
    let (ready, prepared) = mpsc::sync_channel(1);
    let prepare = std::thread::spawn(move || {
        ready
            .send(pausing.pause_for_restart(Duration::from_secs(3)))
            .unwrap()
    });
    assert!(prepared.recv_timeout(Duration::from_millis(30)).is_err());
    release.send(()).unwrap();
    writer.join().unwrap().unwrap();
    let pause = prepared
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    prepare.join().unwrap();
    assert_eq!(
        store.read("pair").unwrap().unwrap().value,
        json!({"first":1,"second":1})
    );
    assert_eq!(
        store.write("new", json!(2)).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(store.pause_for_restart(Duration::from_millis(10)).is_err());
    assert_eq!(
        store.write("new", json!(2)).unwrap_err().kind(),
        io::ErrorKind::WouldBlock,
        "rejected duplicate pause cannot release original"
    );
    drop(pause);
    store.write("new", json!(2)).unwrap();
}

#[test]
fn timed_out_barrier_restores_admission_without_losing_accepted_write() {
    let fixture = Fixture::new();
    let store = fixture.open();
    let (entered, started) = mpsc::sync_channel(1);
    let (release, released) = mpsc::sync_channel(1);
    let writing = store.clone();
    let writer = std::thread::spawn(move || {
        writing.transaction(move |tx| {
            entered.send(()).unwrap();
            released.recv_timeout(Duration::from_secs(5)).unwrap();
            tx.write("prior", json!(1))
        })
    });
    started.recv_timeout(Duration::from_secs(2)).unwrap();
    let start = Instant::now();
    let error = store
        .pause_for_restart(Duration::from_millis(30))
        .err()
        .expect("barrier must wait for prior write");
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(start.elapsed() < Duration::from_secs(1));
    release.send(()).unwrap();
    writer.join().unwrap().unwrap();
    store.write("after", json!(2)).unwrap();
    assert_eq!(store.read("prior").unwrap().unwrap().value, json!(1));
}
