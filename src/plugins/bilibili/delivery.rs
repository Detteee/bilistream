use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryCause {
    RateLimited,
    TooLong,
    AccountNotLoggedIn,
    CsrfRejected,
    InvalidRequest,
    ContentFiltered,
    Duplicate,
    OtherRefusal,
    HttpError,
    TransportError,
    Timeout,
    InvalidResponse,
    LocalPayload,
    Busy,
    ContextChanged,
    DeadlineExpired,
    CancelledInFlight,
    EchoUnconfirmed,
}

impl DeliveryCause {
    pub fn label(self) -> &'static str {
        match self {
            Self::RateLimited => "平台限制发送频率",
            Self::TooLong => "超过平台弹幕长度限制",
            Self::AccountNotLoggedIn => "发送账号未登录",
            Self::CsrfRejected => "发送校验失败",
            Self::InvalidRequest => "平台拒绝了发送请求",
            Self::ContentFiltered => "平台提示内容被过滤",
            Self::Duplicate => "平台提示重复弹幕",
            Self::OtherRefusal => "平台拒绝消息，具体原因未识别",
            Self::HttpError => "HTTP 响应未确认发送结果",
            Self::TransportError => "连接异常，发送结果未确认",
            Self::Timeout => "请求超时，发送结果未确认",
            Self::InvalidResponse => "接口响应无法识别，发送结果未确认",
            Self::LocalPayload => "未发送：内容为空、过长或表情标识无效",
            Self::Busy => "发送繁忙，未发送",
            Self::ContextChanged => "发送条件已变化，后续发送取消",
            Self::DeadlineExpired => "发送时限已过，后续发送取消",
            Self::CancelledInFlight => "发送等待已取消，在途请求结果未确认",
            Self::EchoUnconfirmed => "接口已接受，回显未确认",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryBasis {
    ApiCode,
    ApiMessage,
    ApiMsg,
    ApiFields,
    HttpStatus,
    Transport,
    LocalGuard,
    LocalValidation,
    EchoObservation,
}

impl DeliveryBasis {
    pub fn label(self) -> &'static str {
        match self {
            Self::ApiCode => "接口错误码",
            Self::ApiMessage => "接口 message",
            Self::ApiMsg => "接口 msg",
            Self::ApiFields => "接口响应字段",
            Self::HttpStatus => "HTTP 状态",
            Self::Transport => "请求连接",
            Self::LocalGuard => "本地发送条件",
            Self::LocalValidation => "本地内容校验",
            Self::EchoObservation => "房间回显",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct DeliveryDiagnostic {
    pub cause: DeliveryCause,
    pub basis: DeliveryBasis,
    pub api_code: Option<i64>,
    pub http_status: Option<u16>,
}

impl DeliveryDiagnostic {
    pub(crate) const fn new(cause: DeliveryCause, basis: DeliveryBasis) -> Self {
        Self {
            cause,
            basis,
            api_code: None,
            http_status: None,
        }
    }

    pub(crate) fn transport(error: &reqwest::Error) -> Self {
        Self::new(
            if error.is_timeout() {
                DeliveryCause::Timeout
            } else {
                DeliveryCause::TransportError
            },
            DeliveryBasis::Transport,
        )
    }
}

impl std::fmt::Display for DeliveryDiagnostic {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.cause.label())
    }
}

impl std::error::Error for DeliveryDiagnostic {}

pub(super) fn response(value: &Value) -> Result<(), DeliveryDiagnostic> {
    let invalid = DeliveryDiagnostic {
        api_code: value["code"].as_i64(),
        ..DeliveryDiagnostic::new(DeliveryCause::InvalidResponse, DeliveryBasis::ApiFields)
    };
    let code = invalid.api_code.ok_or(invalid)?;
    let field = |name| match &value[name] {
        Value::Null => Ok(""),
        Value::String(text) => Ok(text.trim()),
        _ => Err(invalid),
    };
    let message = field("message")?;
    let msg = field("msg")?;
    if code == 0 && message.is_empty() && msg.is_empty() {
        return Ok(());
    }
    let known = match code {
        10030 | 10031 => Some(DeliveryCause::RateLimited),
        1003212 => Some(DeliveryCause::TooLong),
        -101 => Some(DeliveryCause::AccountNotLoggedIn),
        -111 => Some(DeliveryCause::CsrfRejected),
        -400 => Some(DeliveryCause::InvalidRequest),
        _ => None,
    };
    let explicit = |text| match text {
        "filtered" => DeliveryCause::ContentFiltered,
        "repeat" => DeliveryCause::Duplicate,
        _ => DeliveryCause::OtherRefusal,
    };
    let (cause, basis) = if let Some(cause) = known {
        (cause, DeliveryBasis::ApiCode)
    } else if message.is_empty() && msg.is_empty() {
        (DeliveryCause::OtherRefusal, DeliveryBasis::ApiCode)
    } else if msg.is_empty() {
        (explicit(message), DeliveryBasis::ApiMessage)
    } else if message.is_empty() {
        (explicit(msg), DeliveryBasis::ApiMsg)
    } else {
        let cause = explicit(message);
        (
            if cause == explicit(msg) {
                cause
            } else {
                DeliveryCause::OtherRefusal
            },
            DeliveryBasis::ApiFields,
        )
    };
    Err(DeliveryDiagnostic {
        cause,
        basis,
        api_code: Some(code),
        http_status: None,
    })
}
