//! Errors shared by assistant domain writes and their recovery receipts.

use crate::notify::llm::knowledge;

#[derive(Debug)]
pub(crate) enum Error {
    Knowledge(knowledge::Error),
    Invalid(&'static str),
    Capacity(&'static str),
    NotFound,
    Conflict(u64),
    Revoked,
    LifecycleInactive,
    OperationEpochChanged,
    ReceiptExpired,
    OperationReused,
    CatalogueChanged,
    ImpactChanged,
}

impl Error {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Knowledge(error) => error.code(),
            Self::Invalid(_) => "assistant_invalid",
            Self::Capacity(_) => "assistant_capacity",
            Self::NotFound => "assistant_not_found",
            Self::Conflict(_) => "revision_conflict",
            Self::Revoked => "assistant_revoked",
            Self::LifecycleInactive => "assistant_not_ready",
            Self::OperationEpochChanged => "operation_epoch_changed",
            Self::ReceiptExpired => "receipt_expired",
            Self::OperationReused => "operation_reused",
            Self::CatalogueChanged => "catalogue_changed",
            Self::ImpactChanged => "impact_changed",
        }
    }
}

impl From<knowledge::Error> for Error {
    fn from(value: knowledge::Error) -> Self {
        match value {
            knowledge::Error::Revoked => Self::Revoked,
            value => Self::Knowledge(value),
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(value: rusqlite::Error) -> Self {
        Self::Knowledge(knowledge::Error::Db(value))
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Knowledge(error) => write!(formatter, "{error}"),
            Self::Invalid(reason) => write!(formatter, "助手内容无效：{reason}"),
            Self::Capacity(reason) => write!(formatter, "助手内容容量已满：{reason}"),
            Self::NotFound => write!(formatter, "内容条目或操作记录不存在"),
            Self::Conflict(_) => write!(formatter, "内容条目已变更，请重新读取后操作"),
            Self::Revoked => write!(formatter, "来源、记忆绑定或授权已改变"),
            Self::LifecycleInactive => write!(formatter, "助手内容存储尚未就绪"),
            Self::OperationEpochChanged => {
                write!(formatter, "操作凭据已更新，请读取核对后重新操作")
            }
            Self::ReceiptExpired => write!(
                formatter,
                "原操作回执已回收，请核对当前内容；不能据此判断未提交"
            ),
            Self::OperationReused => write!(formatter, "此操作标识已用于不同内容"),
            Self::CatalogueChanged => write!(formatter, "内容目录已变化，请保留草稿并刷新列表"),
            Self::ImpactChanged => write!(formatter, "关联内容已变化，请重新核对影响"),
        }
    }
}

impl std::error::Error for Error {}
