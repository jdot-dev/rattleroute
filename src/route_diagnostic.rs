//! Bounded diagnostics from the named-route listener, never raw provider text.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reason {
    Unauthorized,
    InvalidChatRequest,
    RequestTooLarge,
    UnknownRoute,
    RouterBusy,
    NoEligibleTarget,
    UpstreamRefused,
    UpstreamRejectedRequest,
    UnverifiedUpstreamModel,
    ReviewPendingAttempt,
    CheckRouteStateAndPolicy,
    OutputLimit,
    InputLimit,
    StreamUnsupported,
    ToolsUnsupported,
    TemperatureUnsupported,
    UnpricedDisabled,
    Busy,
    Review,
    MissingKey,
    LeaseClosed,
    Cooldown,
    DailyLimit,
    MinuteLimit,
    ConnectFailed,
    GatewayRefused,
    RateLimited,
    AuthRefused,
    InvalidUpstreamRequest,
}

impl Reason {
    pub fn blocked(value: &str) -> Self {
        match value {
            "output_limit" => Self::OutputLimit,
            "input_limit" => Self::InputLimit,
            "stream_unsupported" => Self::StreamUnsupported,
            "tools_unsupported" => Self::ToolsUnsupported,
            "temperature_unsupported" => Self::TemperatureUnsupported,
            "unpriced_disabled" => Self::UnpricedDisabled,
            "busy" => Self::Busy,
            "review" => Self::Review,
            "missing_key" => Self::MissingKey,
            "lease_closed" => Self::LeaseClosed,
            "cooldown" => Self::Cooldown,
            "daily_limit" => Self::DailyLimit,
            "minute_limit" => Self::MinuteLimit,
            _ => Self::NoEligibleTarget,
        }
    }
    pub fn refused(value: &str) -> Self {
        match value {
            "connect_failed" => Self::ConnectFailed,
            "lease_closed" => Self::LeaseClosed,
            "gateway_refused" => Self::GatewayRefused,
            "rate_limited" => Self::RateLimited,
            "auth_refused" => Self::AuthRefused,
            "invalid_upstream_request" => Self::InvalidUpstreamRequest,
            _ => Self::UpstreamRefused,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Dispatch {
    NotDispatched,
    UpstreamResponse,
    Uncertain,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Diagnostic {
    pub reason: Reason,
    pub dispatch: Dispatch,
    // Counts this request's durable local reservations, not upstream charges.
    pub local_debits: Option<usize>,
    pub retry_after_seconds: Option<u64>,
}

impl Diagnostic {
    pub fn local(reason: Reason) -> Self {
        Self {
            reason,
            dispatch: Dispatch::NotDispatched,
            local_debits: Some(0),
            retry_after_seconds: None,
        }
    }
    pub fn unknown(reason: Reason, local_debits: Option<usize>) -> Self {
        Self {
            reason,
            dispatch: Dispatch::Uncertain,
            local_debits,
            retry_after_seconds: None,
        }
    }
    pub fn refused(reason: Reason, responded: bool, debits: usize, delay: u64) -> Self {
        Self {
            reason,
            dispatch: if responded {
                Dispatch::UpstreamResponse
            } else {
                Dispatch::NotDispatched
            },
            local_debits: Some(debits),
            retry_after_seconds: (delay > 0).then_some(delay),
        }
    }
}
