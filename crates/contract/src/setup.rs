//! The page of an addon for this computer: one JSON line in each direction for each step.

use crate::agent::Tone;
use serde::{Deserialize, Serialize};

/// The first line on stdin. Then a `SetupAnswer` for each answer of the user. Each line on stdout is a
/// `SetupState`.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Hello {
    pub contract: u32,
    /// The user sits at this computer, so a browser opens here.
    pub local: bool,
}

/// Everything that the page shows now.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SetupState {
    pub text: String,
    #[serde(default = "unknown")]
    pub tone: Tone,
    #[serde(default)]
    pub link: Option<SetupLink>,
    #[serde(default)]
    pub input: Option<SetupInput>,
    /// An addon of an earlier version writes one, as `choice`.
    #[serde(default, alias = "choice", deserialize_with = "choices", skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<SetupChoice>,
    #[serde(default)]
    pub buttons: Vec<Control>,
}

fn unknown() -> Tone {
    Tone::Unknown
}

fn choices<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Vec<SetupChoice>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Read {
        All(Vec<SetupChoice>),
        One(Option<SetupChoice>),
    }
    Ok(match Read::deserialize(from)? {
        Read::All(all) => all,
        Read::One(one) => one.into_iter().collect(),
    })
}

/// For the browser in front of the user, and only after a click.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SetupLink {
    pub title: String,
    /// Always https.
    pub url: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SetupInput {
    pub id: String,
    pub label: String,
}

/// A setting with a fixed list of values. A pick is an answer at once, and the next state shows what holds.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SetupChoice {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub options: Vec<Control>,
    /// The id of the option that holds now.
    pub value: String,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(untagged)]
pub enum SetupAnswer {
    Button {
        button: String,
    },
    /// The text can be a secret. Nobody logs it.
    Input {
        input: String,
        text: String,
    },
    Choice {
        choice: String,
        /// The id of the option.
        option: String,
    },
}

impl std::fmt::Debug for SetupAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SetupAnswer::Button { button } => write!(f, "Button({button:?})"),
            SetupAnswer::Input { input, .. } => write!(f, "Input({input:?}, ..)"),
            SetupAnswer::Choice { choice, option } => write!(f, "Choice({choice:?}, {option:?})"),
        }
    }
}

/// A button, an option of a list, or something that the user can do with an agent.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Control {
    pub id: String,
    pub title: String,
    /// Of an agent: the addon's page for this computer does the same in a window. The control still works,
    /// with a terminal.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub setup: bool,
}
