use super::*;

pub(crate) fn validate_receipt(receipt: &OperationReceipt) -> Result<(), Error> {
    if receipt.epoch == 0
        || receipt.epoch > i64::MAX as u64
        || receipt.at > i64::MAX as u64
        || !valid_id(&receipt.operation_id)
        || !valid_id(&receipt.operation_kind)
        || !knowledge::replication::valid_receipt(&receipt.request_digest)
        || encode(receipt)?.len() > 8192
    {
        return Err(Error::Invalid("operation_receipt"));
    }
    match &receipt.result {
        OperationResult::Entries { entries }
            if entries.len() > 50
                || entries.iter().any(|entry| {
                    !valid_id(&entry.id) || entry.revision == 0 || entry.revision > i64::MAX as u64
                }) =>
        {
            Err(Error::Invalid("operation_receipt"))
        }
        OperationResult::Publication {
            document_id,
            revision,
            body_sha256,
            block_ids,
        } if !valid_id(document_id)
            || *revision == 0
            || *revision > i64::MAX as u64
            || !knowledge::replication::valid_receipt(body_sha256)
            || block_ids.len() > 128
            || block_ids.iter().any(|id| !valid_id(id)) =>
        {
            Err(Error::Invalid("operation_receipt"))
        }
        OperationResult::PluginChanged {
            plugin_id,
            revision,
            generation,
            affected_count,
            outcome_digest,
            import,
        } if !crate::notify::llm::characters::profiles::valid_id(plugin_id)
            || *revision == 0
            || *revision > i64::MAX as u64
            || *generation > i64::MAX as u64
            || *affected_count > 16384
            || !knowledge::replication::valid_receipt(outcome_digest)
            || import.as_ref().is_some_and(|import| {
                !import.identity.valid()
                    || import.identity.plugin_id != *plugin_id
                    || import.artwork_generation == 0
                    || import.artwork_generation > i64::MAX as u64
            }) =>
        {
            Err(Error::Invalid("operation_receipt"))
        }
        _ => Ok(()),
    }
}
