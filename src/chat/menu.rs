//! Finds a selection menu on the terminal screen.
//!
//! Agents ask for permissions, trust in a folder or plan approval with a menu
//! drawn in the terminal. Nothing about it crosses the model API, so it is
//! read from the screen: a line with a cursor (`❯`) and lines of options
//! aligned in the same column. This depends on how agents draw their menus
//! and can fail when they change.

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
}

const CURSORS: [char; 4] = ['❯', '›', '▶', '>'];
const FRAME: [char; 3] = ['│', '┃', '|'];
const BORDERS: &str = "╭╮╰╯─━═┌┐└┘├┤│┃|";
/// Key hints that menus draw. "esc to interrupt" is not one: the agent shows
/// it under its prompt on every running turn.
const HINTS: [&str; 8] = [
    "enter to",
    "esc to cancel",
    "to navigate",
    "to select",
    "to confirm",
    "↑/↓",
    "press enter",
    "enter to continue",
];

fn is_margin(c: char) -> bool {
    c.is_whitespace() || FRAME.contains(&c)
}

fn is_border_line(line: &[char]) -> bool {
    line.iter()
        .all(|c| c.is_whitespace() || BORDERS.contains(*c))
}

fn trim_margin(chars: &[char]) -> String {
    let start = chars
        .iter()
        .position(|c| !is_margin(*c))
        .unwrap_or(chars.len());
    let end = chars
        .iter()
        .rposition(|c| !is_margin(*c))
        .map_or(start, |i| i + 1);
    chars[start..end].iter().collect()
}

/// How far a description may be indented from its option, in columns. A
/// preview panel is much further away.
const MAX_DETAIL_INDENT: usize = 8;

/// `[✔] Olives` → (Some(true), "Olives"); a label without a box is returned
/// as it is.
fn tick_box(text: &str) -> (Option<bool>, String) {
    let mut chars = text.chars();
    if chars.next() == Some('[')
        && let Some(mark) = chars.next()
        && chars.next() == Some(']')
    {
        let label: String = chars.collect();
        return (Some(mark != ' '), label.trim().to_string());
    }
    (None, text.to_string())
}

/// Drops what the agent draws to the right of an option (a preview panel):
/// it starts after a gap of three or more spaces.
fn without_side_panel(text: &str) -> String {
    match text.find("   ") {
        Some(end) => text[..end].trim_end().to_string(),
        None => text.to_string(),
    }
}

/// `3. Yes` → ("3", "Yes").
fn numbered(text: &str) -> Option<(String, String)> {
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let rest = &text[digits.len()..];
    let rest = rest.strip_prefix('.').or_else(|| rest.strip_prefix(')'))?;
    rest.starts_with(char::is_whitespace)
        .then(|| (digits, rest.trim().to_string()))
}

/// The menu on screen, if there is one.
pub fn find(rows: &[String]) -> Option<Menu> {
    let lines: Vec<Vec<char>> = rows.iter().map(|row| row.chars().collect()).collect();
    (0..lines.len())
        .rev()
        .find_map(|cursor_row| menu_at(&lines, cursor_row))
}

fn menu_at(lines: &[Vec<char>], cursor_row: usize) -> Option<Menu> {
    let line = &lines[cursor_row];
    // margin, cursor, spaces, text
    let margin = line.iter().take_while(|c| is_margin(**c)).count();
    if !CURSORS.contains(line.get(margin)?) {
        return None;
    }
    let spaces = line[margin + 1..]
        .iter()
        .take_while(|c| c.is_whitespace())
        .count();
    if spaces == 0 {
        return None;
    }
    let column = margin + 1 + spaces;
    let selected_text = trim_margin(line.get(column..)?);
    if selected_text.is_empty() {
        return None;
    }
    let selected_is_numbered = numbered(&selected_text).is_some();

    let has_prefix =
        |line: &[char]| line.len() > column && line[..column].iter().all(|c| is_margin(*c));
    let option_line = |line: &[char]| {
        has_prefix(line)
            && line[column] != ' '
            && (!selected_is_numbered
                || numbered(&line[column..].iter().collect::<String>()).is_some())
    };
    let continuation = |line: &[char]| {
        has_prefix(line)
            && line[column] == ' '
            && !line.iter().all(|c| c.is_whitespace())
            && !is_border_line(line)
    };
    let blank = |line: &[char]| line.iter().all(|c| is_margin(*c));

    // The block of rows holding the options.
    let mut first = cursor_row;
    for row in (0..cursor_row).rev() {
        let line = &lines[row];
        if option_line(line) {
            first = row;
        } else if (continuation(line) || blank(line))
            && row >= 1
            && (option_line(&lines[row - 1]) || continuation(&lines[row - 1]))
        {
            continue;
        } else {
            break;
        }
    }
    let mut last = cursor_row;
    for row in cursor_row + 1..lines.len() {
        let line = &lines[row];
        if option_line(line) || continuation(line) {
            last = row;
        } else if blank(line) && row + 1 < lines.len() && option_line(&lines[row + 1]) {
            continue;
        } else {
            break;
        }
    }
    // The rows under an option's label are its description, or the rest of a
    // label that wraps. The agent can also draw a preview to the right of the
    // options, which is none of those.
    let mut options: Vec<(String, String, bool)> = Vec::new();
    let mut submit_row = false;
    let mut panel = false;
    for (row, line) in lines.iter().enumerate().take(last + 1).skip(first) {
        if row == cursor_row {
            panel |= without_side_panel(&selected_text) != selected_text;
            options.push((without_side_panel(&selected_text), String::new(), true));
        } else if option_line(line) {
            let shown = trim_margin(&line[column..]);
            panel |= without_side_panel(&shown) != shown;
            options.push((without_side_panel(&shown), String::new(), false));
        } else if continuation(line) {
            let text = without_side_panel(&trim_margin(&line[column..]));
            let indent = line[column..].iter().take_while(|c| **c == ' ').count();
            if text.is_empty() || is_border_line(line) || indent > MAX_DETAIL_INDENT {
                // Rows with nothing but the panel's frame or text.
                panel |= !line.iter().all(|c| c.is_whitespace());
                continue;
            }
            if text == "Submit" {
                submit_row = true;
            } else if let Some((_, detail, _)) = options.last_mut() {
                if !detail.is_empty() {
                    detail.push(' ');
                }
                detail.push_str(&text);
            }
        }
    }
    if options.len() < 2 {
        return None;
    }
    let options: Vec<MenuOption> = options
        .into_iter()
        .map(|(text, detail, selected)| {
            let (number, text) = match numbered(&text) {
                Some((number, label)) => (Some(number), label),
                None => (None, text),
            };
            let (checked, label) = tick_box(&text);
            MenuOption {
                label,
                detail,
                checked,
                number,
                selected,
            }
        })
        .collect();
    let multiple = submit_row || options.iter().any(|option| option.checked.is_some());
    let all_numbered = options
        .iter()
        .enumerate()
        .all(|(index, option)| option.number.as_deref() == Some(&(index + 1).to_string()));
    let hint = lines[cursor_row + 1..lines.len().min(cursor_row + 14)]
        .iter()
        .any(|line| {
            let text = line.iter().collect::<String>().to_lowercase();
            HINTS.iter().any(|hint| text.contains(hint))
        });
    // Without numbers or a key hint, the cursor is probably the agent's own
    // prompt box.
    if !all_numbered && !hint {
        return None;
    }

    // Text above the options: a title, a body, and the question.
    let mut context: Vec<String> = Vec::new();
    for row in (first.saturating_sub(16)..first).rev() {
        let line = &lines[row];
        if is_border_line(line) && !line.iter().all(|c| c.is_whitespace()) {
            break;
        }
        let text = trim_margin(line);
        // Dotted rules around a file preview or a diff.
        if !text.is_empty() && text.chars().all(|c| "╌┄┈┅┉".contains(c)) {
            continue;
        }
        context.insert(0, text);
    }
    while context.first().is_some_and(|line| line.trim().is_empty()) {
        context.remove(0);
    }
    while context.last().is_some_and(|line| line.trim().is_empty()) {
        context.pop();
    }
    let mut question = String::new();
    if context
        .last()
        .is_some_and(|line| line.trim_end().ends_with('?'))
    {
        question = context.pop().unwrap_or_default().trim().to_string();
    }
    let mut title = String::new();
    if !context.is_empty() {
        title = context.remove(0).trim().to_string();
        if title.chars().count() > 70 {
            context.insert(0, std::mem::take(&mut title));
        }
    }
    let mut body = context.join("\n");
    while body.contains("\n\n\n") {
        body = body.replace("\n\n\n", "\n\n");
    }
    Some(Menu {
        needs_enter: panel,
        multiple,
        title,
        body,
        question,
        options,
    })
}

/// The keys that pick option `index` of the menu.
pub fn keys_for(menu: &Menu, index: usize) -> Option<String> {
    let option = menu.options.get(index)?;
    if menu.options.iter().all(|option| option.number.is_some()) {
        let number = option.number.clone()?;
        return Some(if menu.needs_enter {
            format!("{number}\r")
        } else {
            number
        });
    }
    let current = menu.options.iter().position(|option| option.selected)?;
    let arrow = if index > current { "\x1b[B" } else { "\x1b[A" };
    Some(format!("{}\r", arrow.repeat(index.abs_diff(current))))
}

/// The keys that submit a menu of tickable options: the Submit row is under
/// the last option.
pub fn submit_keys(menu: &Menu) -> Option<String> {
    if !menu.multiple {
        return None;
    }
    let current = menu.options.iter().position(|option| option.selected)?;
    Some(format!(
        "{}\r",
        "\x1b[B".repeat(menu.options.len().saturating_sub(current))
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(text: &str) -> Vec<String> {
        text.lines().map(String::from).collect()
    }

    #[test]
    fn a_message_in_the_history_is_not_a_menu_while_the_agent_works() {
        // The agent's own screen: a past message with a cursor, tool lines
        // under it, and the "esc to interrupt" hint of a running turn.
        let screen = "\
❯ add the backup on shutdown
  ⎿  Read 2 files
  ⎿  Updated tracker/README.md +4 -1

✻ Working… (12s · esc to interrupt)

────────────────────────────────
❯ 
────────────────────────────────
  ⏵⏵ bypass permissions on";
        assert_eq!(find(&rows(screen)), None);
    }

    #[test]
    fn numbered_permission_menu() {
        let menu = find(&rows(
            "\
╭────────────────────────────────╮
│ Bash command                   │
│   rm -rf build                 │
│ Do you want to proceed?        │
│ ❯ 1. Yes                       │
│   2. Yes, and don't ask again  │
│   3. No, and tell Claude (esc) │
╰────────────────────────────────╯",
        ))
        .unwrap();
        assert_eq!(menu.title, "Bash command");
        assert_eq!(menu.question, "Do you want to proceed?");
        assert!(menu.body.contains("rm -rf build"));
        assert_eq!(menu.options.len(), 3);
        assert_eq!(menu.options[1].label, "Yes, and don't ask again");
        assert_eq!(keys_for(&menu, 2).as_deref(), Some("3"));
    }

    #[test]
    fn dotted_rules_around_a_preview_are_dropped() {
        let menu = find(&rows(
            "\
 Create file
 ../notes.txt
 ╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
 1 hello
 ╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
 Do you want to create notes.txt?
 ❯ 1. Yes
   2. No",
        ))
        .unwrap();
        assert_eq!(menu.title, "Create file");
        assert_eq!(menu.body, "../notes.txt\n1 hello");
        assert_eq!(menu.options.len(), 2);
    }

    #[test]
    fn a_preview_panel_beside_the_options_is_not_part_of_them() {
        let menu = find(&rows(
            "\
 ☐ Demo

Which slide first?

❯ 1. Title slide               ┌──────────────┐
    (Recommended)              │  TITLE       │
  2. Two columns               └──────────────┘
  3. Key figures

────────────────────────────────────
  Chat about this

Enter to select · ↑/↓ to navigate · Esc to cancel",
        ))
        .unwrap();
        assert_eq!(menu.question, "Which slide first?");
        let labels: Vec<&str> = menu.options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Title slide", "Two columns", "Key figures"]);
        assert_eq!(menu.options[0].detail, "(Recommended)");
        assert_eq!(keys_for(&menu, 1).as_deref(), Some("2\r"));
    }

    /// The screen of a real Claude Code (2.1.332) asking a question whose
    /// options have previews.
    #[test]
    fn claude_codes_question_with_previews() {
        let menu = find(&rows(
            "\
────────────────────────────────────────────────────────────────────────────────
 ☐ Démo choix

Démo : quel type de slide aimeriez-vous ajouter en premier à la présentation ?

❯ 1. Slide de titre               ┌──────────────────────────────────────────┐
    (Recommandé)                  │ ┌──────────────────────────┐             │
  2. Slide en deux colonnes       │ │                          │             │
  3. Slide de chiffres clés       │ │     TITRE PRINCIPAL      │             │
                                  │ │     Sous-titre           │             │
                                  │ │     26 novembre 2026     │             │
                                  │ │                          │             │
                                  │ └──────────────────────────┘             │
                                  └──────────────────────────────────────────┘

                                  Notes: press n to add notes

────────────────────────────────────────────────────────────────────────────────
  Chat about this

Enter to select · ↑/↓ to navigate · n to add notes · Esc to cancel",
        ))
        .unwrap();
        assert_eq!(menu.title, "☐ Démo choix");
        assert!(menu.question.starts_with("Démo : quel type de slide"));
        let labels: Vec<&str> = menu.options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Slide de titre",
                "Slide en deux colonnes",
                "Slide de chiffres clés"
            ]
        );
        // With a preview, a number only moves the cursor.
        assert!(menu.needs_enter);
        assert_eq!(keys_for(&menu, 2).as_deref(), Some("3\r"));
    }

    /// Descriptions under each option (Claude Code 2.1.332).
    #[test]
    fn options_with_descriptions() {
        let menu = find(&rows(
            "\
 ☐ Transition

Which slide transition style would you like to use?

❯ 1. Fade
     Slides dissolve smoothly into one another; subtle and professional.
  2. Slide
     Each new slide pushes in from the side, giving a sense of forward motion.
  3. Zoom
     Slides scale in from the center for a more dynamic, attention-grabbing effect.
  4. Type something.
──────────────────────────────────────────────────────────────────────────────
  5. Chat about this

Enter to select · ↑/↓ to navigate · Esc to cancel",
        ))
        .unwrap();
        assert!(!menu.multiple && !menu.needs_enter);
        assert_eq!(keys_for(&menu, 1).as_deref(), Some("2"));
        let labels: Vec<&str> = menu.options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Fade", "Slide", "Zoom", "Type something."]);
        assert!(menu.options[1].detail.starts_with("Each new slide pushes"));
        assert_eq!(
            menu.question,
            "Which slide transition style would you like to use?"
        );
    }

    /// Tickable options and a Submit row; digits tick, the Submit row is
    /// reached with the arrow keys.
    #[test]
    fn options_that_can_be_ticked() {
        let menu = find(&rows(
            "\
←  ☐ Sections  ✔ Submit  →

Which toppings would you like?

❯ 1. [✔] Mushrooms
         Sliced, earthy, and lightly sautéed.
  2. [ ] Pepperoni
         Classic spicy cured sausage slices.
  3. [✔] Olives
         Black olives for a briny, salty bite.
  4. [ ] Type something
     Submit
──────────────────────────────────────────────────────────────────────────────
  5. Chat about this

Enter to select · ↑/↓ to navigate · Esc to cancel",
        ))
        .unwrap();
        assert!(menu.multiple);
        let ticks: Vec<(&str, Option<bool>)> = menu
            .options
            .iter()
            .map(|o| (o.label.as_str(), o.checked))
            .collect();
        assert_eq!(
            ticks,
            [
                ("Mushrooms", Some(true)),
                ("Pepperoni", Some(false)),
                ("Olives", Some(true)),
                ("Type something", Some(false)),
            ]
        );
        assert_eq!(keys_for(&menu, 1).as_deref(), Some("2"));
        // Four rows to go down from the first to reach Submit.
        assert_eq!(
            submit_keys(&menu).as_deref(),
            Some("\x1b[B\x1b[B\x1b[B\x1b[B\r")
        );
    }

    /// The tab bar of several questions, and the review that follows them.
    #[test]
    fn several_questions_and_their_review() {
        let first = find(&rows(
            "\
←  ☐ Theme  ☐ Language  ✔ Submit  →

Which theme should the slides use?

❯ 1. Dark
     Light text on a dark background.
  2. Light
     Dark text on a light background.
  3. Type something.
──────────────────────────────────────────────────────────────────────────────
  4. Chat about this

Enter to select · Tab/Arrow keys to navigate · Esc to cancel",
        ))
        .unwrap();
        assert_eq!(first.question, "Which theme should the slides use?");
        assert_eq!(first.options.len(), 3);
        let review = find(&rows(
            "\
←  ☒ Theme  ☒ Language  ✔ Submit  →

Review your answers

 ● Which theme would you like to use?
   → Dark

❯ 1. Submit answers
  2. Cancel",
        ))
        .unwrap();
        assert_eq!(review.options.len(), 2);
        assert_eq!(review.options[0].label, "Submit answers");
        assert_eq!(keys_for(&review, 1).as_deref(), Some("2"));
    }

    /// The permission menu of Claude Code for a shell command.
    #[test]
    fn permission_with_a_tip_and_dotted_rules() {
        let menu = find(&rows(
            "\
 Bash command
 Tip: auto mode handles these prompts for you — choose \"switch to auto mode\" below
 List first three entries in /etc
╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
 ls /etc | head -3
╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
 Do you want to proceed?
 ❯ 1. Yes
   2. Yes, allow reading from /etc from this project
   3. Yes, and switch to auto mode · auto mode handles these prompts for you
   4. No

 Esc to cancel · Tab to amend",
        ))
        .unwrap();
        assert_eq!(menu.question, "Do you want to proceed?");
        assert!(menu.body.contains("ls /etc | head -3"));
        assert_eq!(menu.options.len(), 4);
        assert_eq!(menu.options[3].label, "No");
    }

    /// The plan approval of Claude Code: a hint under the last option.
    #[test]
    fn plan_approval() {
        let menu = find(&rows(
            "\
   Claude has written up a plan and is ready to execute. Would you like to proceed?

   ❯ 1. Yes, and use auto mode
     2. Yes, manually approve edits
     3. Tell Claude what to change
        shift+tab to approve with this feedback

   ctrl+g to edit in Vim · ~/.claude/plans/x.md",
        ))
        .unwrap();
        assert_eq!(menu.options.len(), 3);
        assert_eq!(menu.options[2].label, "Tell Claude what to change");
    }

    #[test]
    fn unnumbered_menu_is_driven_by_arrows() {
        let menu = find(&rows(
            "\
 Which theme?
 ❯ Dark
   Light
   Other
 Enter to select · ↑/↓ to navigate",
        ))
        .unwrap();
        assert_eq!(menu.options.len(), 3);
        assert_eq!(keys_for(&menu, 2).as_deref(), Some("\x1b[B\x1b[B\r"));
        assert_eq!(keys_for(&menu, 0).as_deref(), Some("\r"));
    }

    #[test]
    fn the_prompt_box_is_not_a_menu() {
        assert!(find(&rows("╭──────╮\n│ > hello │\n╰──────╯")).is_none());
        assert!(find(&rows("> one\n  two")).is_none());
    }
}
