use super::*;
use crate::cluster::membership::{
    Descriptor, Lifecycle, LocalState, Manifest, LOCAL_RECORD, MANIFEST_RECORD,
};
use crate::cluster::peer_auth::{random_id, NodeIdentity};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

mod node;
mod network;

const ENTRY: &str = "cluster::handoff::process_tests::node::isolated_node";
const ROOT: &str = "BILISTREAM_HANDOFF_LAB";
const NODE: &str = "BILISTREAM_HANDOFF_NODE";

fn write_json(path: &Path, value: &impl Serialize) {
    let temporary = path.with_extension("writing");
    std::fs::write(&temporary, serde_json::to_vec(value).unwrap()).unwrap();
    std::fs::rename(temporary, path).unwrap();
}

fn read_json(path: &Path) -> Value {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null)
}

struct Process {
    child: Child,
    directory: PathBuf,
}

impl Process {
    fn start(root: &Path, node: &str) -> Self {
        let directory = root.join(node);
        let log = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(directory.join("process.log"))
            .unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", ENTRY, "--ignored", "--nocapture"])
            .env(ROOT, root)
            .env(NODE, node)
            .env("BILISTREAM_PASSWORD", "synthetic-handoff-lab")
            .env_remove("BILISTREAM_STREAM_RESTART_FD")
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        Self { child, directory }
    }

    fn terminate(&mut self) {
        if self.child.try_wait().unwrap().is_some() {
            return;
        }
        if let Ok(descriptor) = crate::plugins::ffmpeg::handoff::linux::open_pidfd(self.child.id())
        {
            let _ =
                crate::plugins::ffmpeg::handoff::linux::signal_pidfd(&descriptor, libc::SIGSTOP);
        }
        let directory = format!("/proc/{}/task", self.child.id());
        if let Ok(tasks) = std::fs::read_dir(directory) {
            for task in tasks.flatten() {
                let children =
                    std::fs::read_to_string(task.path().join("children")).unwrap_or_default();
                for pid in children
                    .split_whitespace()
                    .filter_map(|value| value.parse::<u32>().ok())
                {
                    if let Ok(descriptor) = crate::plugins::ffmpeg::handoff::linux::open_pidfd(pid)
                    {
                        let _ = crate::plugins::ffmpeg::handoff::linux::signal_pidfd(
                            &descriptor,
                            libc::SIGKILL,
                        );
                    }
                }
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn view(&self) -> Value {
        read_json(&self.directory.join("state.json"))
    }

    async fn command(&self, action: Value) -> Value {
        let id = random_id().unwrap();
        write_json(
            &self.directory.join("command.json"),
            &json!({"id":id,"action":action}),
        );
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            let reply = read_json(&self.directory.join("reply.json"));
            if reply["id"] == id {
                assert_eq!(reply["success"], true, "command failed: {reply}");
                return reply;
            }
            assert!(
                Instant::now() < deadline,
                "node command timed out: {action}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.terminate();
    }
}

struct Lab {
    root: PathBuf,
    processes: HashMap<String, Process>,
    faults: Arc<Mutex<network::Faults>>,
    media: Arc<Mutex<network::Media>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Lab {
    async fn new(scenario: &str) -> Self {
        let root = std::env::var_os("BILISTREAM_HANDOFF_EVIDENCE")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::env::temp_dir()
                    .join(format!("bilistream-handoff-lab-{}", random_id().unwrap()))
            })
            .join(scenario);
        std::fs::create_dir_all(&root).unwrap();
        eprintln!("handoff evidence: {}", root.display());
        let faults = Arc::new(Mutex::new(network::Faults::default()));
        let media = Arc::new(Mutex::new(network::Media::default()));
        let mut tasks = Vec::new();
        let mut stores = Vec::new();
        let mut members = Vec::new();
        for (node, priority) in [("jp", 100), ("ca", 50), ("ny", 0)] {
            let directory = root.join(node);
            std::fs::create_dir_all(&directory).unwrap();
            let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let api_url = format!("http://{}", proxy.local_addr().unwrap());
            let internal = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let internal_address = internal.local_addr().unwrap();
            drop(internal);
            let output = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let destination = format!("tcp://{}", output.local_addr().unwrap());
            write_json(
                &directory.join("launch.json"),
                &json!({"internal":internal_address,"destination":destination}),
            );
            tasks.push(network::proxy(
                proxy,
                node.to_owned(),
                internal_address,
                faults.clone(),
            ));
            tasks.push(network::receiver(output, node.to_owned(), media.clone()));
            let store = Store::open(directory.join("data"), directory.join("key")).unwrap();
            let identity = store.transaction(NodeIdentity::create_in).unwrap();
            let descriptor = Descriptor {
                member_id: identity.public().member_id.clone(),
                public_key: identity.public().public_key.clone(),
                node_id: node.into(),
                name: node.into(),
                api_url,
                priority,
            };
            faults
                .lock()
                .unwrap()
                .names
                .insert(descriptor.member_id.clone(), node.into());
            members.push(descriptor);
            stores.push(store);
        }
        let manifest = Manifest::new(random_id().unwrap(), 1, members.clone(), None).unwrap();
        for (store, member) in stores.iter().zip(&members) {
            let mut cfg = crate::test_support::config(&member.node_id, member.priority);
            cfg.cluster.public_api_url = member.api_url.clone();
            cfg.cluster.heartbeat_interval_secs = 1;
            cfg.cluster.failover_timeout_secs = 6;
            cfg.cluster.peers = members
                .iter()
                .filter(|peer| peer.node_id != member.node_id)
                .map(|peer| crate::config::ClusterPeer {
                    node_id: peer.node_id.clone(),
                    name: peer.name.clone(),
                    api_url: peer.api_url.clone(),
                    priority: peer.priority,
                })
                .collect();
            cfg.history.enabled = false;
            cfg.bililive.room = 0;
            cfg.bililive.enable_danmaku_command = false;
            cfg.youtube.enable_monitor = member.node_id == "jp";
            cfg.enable_youtube_monitor = cfg.youtube.enable_monitor;
            cfg.twitch.enable_monitor = false;
            cfg.enable_twitch_monitor = false;
            cfg.youtube.channel_id = "synthetic-handoff".into();
            cfg.youtube.video_id = Some("synthetic-episode".into());
            let local = LocalState {
                lifecycle: Lifecycle::Managed,
                descriptor: Some(member.clone()),
                ..Default::default()
            };
            let manifest = manifest.clone();
            store
                .transaction(move |transaction| {
                    transaction.write("config.json", serde_json::to_value(cfg).unwrap())?;
                    transaction.write(
                        "areas.json",
                        json!({"areas":[{"id":235,"name":"synthetic","aliases":[],"keywords":[]}]}),
                    )?;
                    transaction.write(LOCAL_RECORD, serde_json::to_value(local).unwrap())?;
                    transaction.write(MANIFEST_RECORD, serde_json::to_value(manifest).unwrap())?;
                    Ok(())
                })
                .unwrap();
        }
        drop(stores);
        let processes = ["jp", "ca", "ny"]
            .into_iter()
            .map(|name| (name.into(), Process::start(&root, name)))
            .collect();
        Self {
            root,
            processes,
            faults,
            media,
            tasks,
        }
    }

    async fn wait(&self, description: &str, condition: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            assert!(
                self.media.lock().unwrap().max_active <= 1,
                "simultaneous publishers: {description}"
            );
            if condition(self) {
                return;
            }
            if Instant::now() >= deadline {
                for (name, process) in &self.processes {
                    eprintln!("{name}: {}", process.view());
                }
                panic!("timed out: {description}; evidence {}", self.root.display());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn bytes(&self, node: &str) -> u64 {
        self.media
            .lock()
            .unwrap()
            .bytes
            .get(node)
            .copied()
            .unwrap_or(0)
    }

    fn block(&self, sender: &str, target: &str, blocked: bool) {
        let mut faults = self.faults.lock().unwrap();
        let link = (sender.to_owned(), target.to_owned());
        if blocked {
            faults.blocked.insert(link);
        } else {
            faults.blocked.remove(&link);
        }
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        for process in self.processes.values_mut() {
            process.terminate();
        }
        for task in &self.tasks {
            task.abort();
        }
        write_json(
            &self.root.join("network.json"),
            &*self.faults.lock().unwrap(),
        );
        write_json(&self.root.join("media.json"), &*self.media.lock().unwrap());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "three isolated signed nodes and local ffmpeg/libx264 fault injection"]
async fn partition_handoff_and_target_restart_keep_one_publisher() {
    exercise_partition(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "three isolated signed nodes and local ffmpeg/libx264 fault injection"]
async fn asymmetric_partition_recovers_in_the_same_process() {
    exercise_partition(false).await;
}

async fn exercise_partition(restart: bool) {
    crate::install_crypto_provider();
    let scenario = if restart {
        "target-restart"
    } else {
        "same-process"
    };
    let mut lab = Lab::new(scenario).await;
    lab.wait("JP initial publisher", |lab| lab.bytes("jp") > 20_000)
        .await;
    let ca_pid = lab.processes["ca"].child.id();
    if !restart {
        lab.faults.lock().unwrap().blocked_stops.insert("jp".into());
    }
    for target in ["ca", "ny"] {
        lab.block("jp", target, true);
    }
    if restart {
        for sender in ["ca", "ny"] {
            lab.block(sender, "jp", true);
        }
    } else {
        lab.wait("asymmetric loss fences JP", |lab| {
            lab.processes["jp"].view()["running"] == false
        })
        .await;
        lab.processes["jp"]
            .command(json!({"kind":"owner","owner":"ny","fault":true}))
            .await;
    }
    lab.wait("JP self-fences and CA awaits source", |lab| {
        let ca = lab.processes["ca"].view();
        ca["owner"] == "ca"
            && ca["pending"]
                .as_array()
                .is_some_and(|pending| pending.contains(&json!("jp")))
            && lab.processes["jp"].view()["running"] == false
    })
    .await;
    assert_eq!(lab.bytes("ca"), 0);
    if restart {
        let old_boot = lab.processes["ca"].view()["boot"].clone();
        lab.processes.get_mut("ca").unwrap().terminate();
        lab.processes
            .insert("ca".into(), Process::start(&lab.root, "ca"));
        lab.wait("CA restart retains blocked handoff", |lab| {
            let ca = lab.processes["ca"].view();
            ca["boot"] != old_boot
                && ca["pending"]
                    .as_array()
                    .is_some_and(|pending| pending.contains(&json!("jp")))
        })
        .await;
        assert_ne!(lab.processes["ca"].child.id(), ca_pid);
    }
    assert_eq!(lab.bytes("ca"), 0);
    let recovered_pid = lab.processes["ca"].child.id();
    lab.processes["jp"]
        .command(json!({"kind":"owner","owner":"ny","fault":true}))
        .await;
    lab.faults.lock().unwrap().drop_stop_replies = 1;
    lab.faults.lock().unwrap().blocked_stops.clear();
    for sender in ["ca", "ny"] {
        lab.block(sender, "jp", false);
    }
    lab.wait("CA resumes while JP still votes NY", |lab| {
        lab.bytes("ca") > 20_000
    })
    .await;
    assert_eq!(lab.processes["jp"].view()["owner"], "ny");
    assert_eq!(lab.processes["ca"].child.id(), recovered_pid);
    let before = lab.bytes("ca");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(lab.bytes("ca") > before);
    assert!(lab.processes["ca"].view()["pending"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(lab.processes["jp"].view()["running"], false);
    assert_eq!(lab.processes["ny"].view()["running"], false);
    for target in ["ca", "ny"] {
        lab.block("jp", target, false);
    }
    lab.processes["jp"]
        .command(json!({"kind":"release_owner"}))
        .await;
    lab.wait("all nodes converge on CA", |lab| {
        lab.processes
            .values()
            .all(|process| process.view()["owner"] == "ca")
    })
    .await;
    let stale = lab
        .faults
        .lock()
        .unwrap()
        .mode_payloads
        .iter()
        .find(|event| event["target"] == "ca" && event["payload"]["active"] == false)
        .unwrap()["payload"]
        .clone();
    let rejected = lab.processes["jp"]
        .command(json!({"kind":"replay","target":"ca","payload":stale}))
        .await;
    assert_eq!(
        rejected["data"]["success"], false,
        "stale demotion must be refused"
    );
    assert_eq!(lab.processes["ca"].view()["running"], true);
    if !restart {
        lab.processes["jp"].command(json!({"kind":"enable"})).await;
        lab.wait("JP recovery reaches coordinator", |lab| {
            lab.processes["ny"].view()["peers"]["jp"]["healthy"] == true
        })
        .await;
        lab.processes["ny"]
            .command(json!({"kind":"switch","target":"jp"}))
            .await;
        let previous = lab.bytes("jp");
        lab.wait("remote coordinator switches back to JP", |lab| {
            lab.bytes("jp") > previous + 20_000
        })
        .await;
        assert_eq!(lab.processes["ca"].view()["running"], false);
    }
    {
        let faults = lab.faults.lock().unwrap();
        assert!(faults.blocked_requests > 0);
        assert_eq!(faults.dropped_replies, 1);
        assert!(faults.signed_requests > 0);
        assert!(faults.stop_request_ids.values().any(|count| *count > 1));
    }
    write_json(
        &lab.root.join("result.json"),
        &json!({"success":true,"ca_before_restart":ca_pid,"ca_after_restart":recovered_pid,"max_publishers":lab.media.lock().unwrap().max_active,"scenario":scenario}),
    );
    for process in lab.processes.values() {
        process.command(json!({"kind":"stop"})).await;
    }
}
