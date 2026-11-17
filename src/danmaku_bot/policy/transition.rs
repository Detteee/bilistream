//! Installed policy decoding belongs only to the reviewed assistant conversion.
use super::*;
use serde_json::Value;

pub(crate) fn prepare(document: Option<&Document>, writer: &str) -> io::Result<Option<Value>> {
    let Some(document) = document.filter(|document| !document.value.is_null()) else {
        return Ok(None);
    };
    let mut value = document.value.clone();
    let policy = value
        .get_mut("policy")
        .and_then(Value::as_object_mut)
        .ok_or_else(invalid)?;
    policy.remove("episodic");
    if let Some(talk) = policy.get_mut("talk") {
        match talk {
            Value::Null => *talk = Value::from(50),
            Value::String(value) => {
                *talk = Value::from(match value.trim() {
                    "quiet" => 25,
                    "chatty" => 100,
                    _ => 50,
                })
            }
            _ => {}
        }
    }
    if let Some(sources) = policy
        .get_mut("knowledge_docs")
        .and_then(Value::as_object_mut)
    {
        for source in sources.values_mut() {
            if let Some(reply) = source.get_mut("reply") {
                match reply.as_str() {
                    Some("search") => *reply = Value::String("on_demand".into()),
                    Some("always") => *reply = Value::String("priority_excerpt".into()),
                    _ => {}
                }
            }
        }
    }
    let record: Record = if value.get("schema").is_some() {
        serde_json::from_value(value).map_err(|_| invalid())?
    } else {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Predecessor {
            stamp: super::super::sync::Stamp,
            policy: Value,
        }
        let old: Predecessor = serde_json::from_value(value).map_err(|_| invalid())?;
        if old.policy.get("mode").is_some() || old.policy.get("memory_link").is_some() {
            return Err(invalid());
        }
        Record {
            stamp: old.stamp.next(writer)?,
            policy: serde_json::from_value::<Policy>(old.policy)
                .map_err(|_| invalid())?
                .canonicalized(),
            ..Record::default()
        }
    };
    record.validate()?;
    let target = serde_json::to_value(record).map_err(io::Error::other)?;
    Ok((target != document.value).then_some(target))
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "assistant_transition_bilibili_policy",
    )
}
