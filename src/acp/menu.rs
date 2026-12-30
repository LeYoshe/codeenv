//! What the person is asked: a permission or a question, as a menu.

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Menu {
    /// A number only moves the cursor (the options come with a preview
    /// panel); Enter picks.
    pub needs_enter: bool,
    /// Options can be ticked, and a row below them submits the choice.
    pub multiple: bool,
    pub title: String,
    pub body: String,
    pub question: String,
    pub options: Vec<MenuOption>,
    /// A page the first option opens: the agent asks the person to go there
    /// (a sign-in, for example).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MenuOption {
    pub label: String,
    /// Text on the rows under the label: a description, or a wrapped label.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// Whether a tickable option is ticked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
    /// The number shown before the option, which can be typed to pick it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<String>,
    /// Where the cursor is.
    pub selected: bool,
    /// The row is a place to write an answer, and its label says what for.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub text: bool,
}
