use mysql_async::Value as MysqlValue;
use serde::{Deserialize, Serialize};

use crate::PollError;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub(crate) enum CursorValue {
    Null,
    Bytes(Vec<u8>),
    Int(i64),
    UInt(u64),
    Float(u32),
    Double(u64),
    Date((u16, u8, u8, u8, u8, u8, u32)),
    Time((bool, u32, u8, u8, u8, u32)),
}

impl From<MysqlValue> for CursorValue {
    fn from(value: MysqlValue) -> Self {
        match value {
            MysqlValue::NULL => Self::Null,
            MysqlValue::Bytes(value) => Self::Bytes(value),
            MysqlValue::Int(value) => Self::Int(value),
            MysqlValue::UInt(value) => Self::UInt(value),
            MysqlValue::Float(value) => Self::Float(value.to_bits()),
            MysqlValue::Double(value) => Self::Double(value.to_bits()),
            MysqlValue::Date(year, month, day, hour, minute, second, micros) => {
                Self::Date((year, month, day, hour, minute, second, micros))
            }
            MysqlValue::Time(negative, days, hours, minutes, seconds, micros) => {
                Self::Time((negative, days, hours, minutes, seconds, micros))
            }
        }
    }
}

impl CursorValue {
    pub(crate) fn into_mysql(self) -> MysqlValue {
        match self {
            Self::Null => MysqlValue::NULL,
            Self::Bytes(value) => MysqlValue::Bytes(value),
            Self::Int(value) => MysqlValue::Int(value),
            Self::UInt(value) => MysqlValue::UInt(value),
            Self::Float(bits) => MysqlValue::Float(f32::from_bits(bits)),
            Self::Double(bits) => MysqlValue::Double(f64::from_bits(bits)),
            Self::Date((year, month, day, hour, minute, second, micros)) => {
                MysqlValue::Date(year, month, day, hour, minute, second, micros)
            }
            Self::Time((negative, days, hours, minutes, seconds, micros)) => {
                MysqlValue::Time(negative, days, hours, minutes, seconds, micros)
            }
        }
    }

    pub(crate) fn encode(&self) -> Result<String, PollError> {
        serde_json::to_string(self).map_err(PollError::Json)
    }

    pub(crate) fn decode(value: &str) -> Result<Self, PollError> {
        serde_json::from_str(value).map_err(PollError::Json)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ProbeToken {
    pub(crate) count: u64,
    pub(crate) maximum: CursorValue,
    /// The session the source was read in; absent where a release before
    /// 0.1.8 read it, in whatever the server's own defaults were.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) session: Option<String>,
    /// A full comparison stopped at `maximum` before the table's end.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) comparing: bool,
    /// Since a comparison of this table took more than one cycle, the tables
    /// with a cursor have not been compared together (see
    /// `run_poll_cycle`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) once_more: bool,
}

/// UTC and utf8mb4, as [`ProbeToken::session`] records it.
pub(crate) const SESSION: &str = "utc,utf8mb4";

impl ProbeToken {
    /// The token a table's state has, if it was read in this session.
    pub(crate) fn of_state(state: &pintail_meta::PollStateRecord) -> Option<Self> {
        Self::of_this_session(state.source_token_json.as_deref()?)
    }

    /// The token `json` holds, if it was read in the session of this release.
    pub(crate) fn of_this_session(json: &str) -> Option<Self> {
        serde_json::from_str::<Self>(json)
            .ok()
            .filter(|token| token.session.as_deref() == Some(SESSION))
    }

    pub(crate) fn encode(&self) -> Result<String, PollError> {
        serde_json::to_string(self).map_err(PollError::Json)
    }
}
