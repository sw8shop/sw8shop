//! An action of an addon: one `Request` on stdin. An addon with `memory = true` prints one `Answer`,
//! another one prints its output as it is.

use crate::{AgentId, ProjectId, TerminalId};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Request {
    pub caller: Caller,
    /// It runs for this computer and no project, in the folder `$SW8SHOP_ADDON_DATA`. Only for an action with
    /// `computer = true` in the manifest.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub computer: bool,
    /// What the caller passed.
    pub input: Value,
    /// With `memory = true`: what the addon kept in this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<Value>,
    /// With `memory = true`: what it kept for each running CLI session of an agent of the project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<HashMap<TerminalId, Value>>,
}

/// Who asks. Every program of the user's account may ask for everything, so it only tells the addon whose
/// request it is.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(untagged)]
pub enum Caller {
    Agent {
        agent: AgentId,
        name: String,
        /// Its own project, which can be another one.
        project: ProjectId,
        /// Its CLI session, only in its own project.
        session: Option<TerminalId>,
    },
    User(User),
}

/// Only the text `"user"`, so that any other caller fails to parse.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum User {
    User,
}

/// What an action of an addon with `memory = true` prints.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub output: String,
    /// `Some(Null)` clears it, `None` keeps it.
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub memory: Option<Value>,
    /// The memory of agents' CLI sessions in the project. `Null` clears one.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub sessions: HashMap<TerminalId, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<Message>,
    /// The call fails with exactly this text, after the memory and the message are kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// For an agent of the project, as soon as it waits for a message.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub agent: AgentId,
    pub text: String,
}

fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

/// What waits for the user in the panel of an addon: the output of the action that `attention` in the
/// manifest names, as JSON.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Attention {
    /// The agents that wait for an answer in the panel.
    pub agents: Vec<AgentId>,
    /// One line about a decision of the user without which something in the panel does not work. No agent
    /// waits for it.
    pub text: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_text_user_is_the_user() {
        assert_eq!(serde_json::to_string(&Caller::User(User::User)).unwrap(), r#""user""#);
        assert_eq!(serde_json::from_str::<Caller>(r#""user""#).unwrap(), Caller::User(User::User));
        assert!(serde_json::from_str::<Caller>(r#""someone""#).is_err());
        assert!(serde_json::from_str::<Caller>("{}").is_err());
    }
}
