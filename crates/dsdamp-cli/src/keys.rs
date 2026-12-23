//! The keymap. `keymap.toml` is the only list of keys: the command line dispatches
//! it, and help text for the command line, the terminal UI and the skin window is
//! rendered from it.
//!
//! The file is a small TOML subset (comments, `key = "..."`, arrays, bools, ints,
//! and `[[binding]]` tables). It ships with the program, so it is not parsed with
//! a TOML library.

use std::collections::HashSet;
use std::sync::OnceLock;

const KEYMAP: &str = include_str!("../keymap.toml");

const ACTIONS: &[&str] = &[
    "toggle-pause",
    "pause",
    "play",
    "stop",
    "next",
    "previous",
    "seek-forward",
    "seek-backward",
    "repeat",
    "shuffle",
    "quit",
    "position",
    "find",
    "erase",
    "add-files",
    "add-file",
    "add-location",
    "add-directory",
    "preferences",
    "file-info",
    "menu",
    "remove",
    "mark",
    "select-all",
    "clear-marks",
    "move",
    "close",
    "close-help",
    "character",
    "open-playlist",
    "new-playlist",
    "save-playlist",
    "paste",
    "stop-after",
    "fade-out",
    "crop",
    "clear-playlist",
    "invert-selection",
    "play-selected",
    "move-rows-up",
    "move-rows-down",
    "volume-up",
    "volume-down",
    "move-focus",
    "shortcut-list",
    "jump-to-file",
    "side-pane",
    "help",
    "outputs",
    "choose-output",
];

const CLI_ACTIONS: &[&str] = &[
    "toggle-pause",
    "pause",
    "play",
    "stop",
    "next",
    "previous",
    "seek-forward",
    "seek-backward",
    "repeat",
    "shuffle",
    "quit",
    "position",
];

const FRONTS: &[&str] = &["cli", "tui", "skin"];
const LETTERS: &[&str] = &["on", "off", "any"];
const CONTEXTS: &[&str] = &["any", "window", "main", "playlist", "dialog", "help", "outputs", "text"];
const FOCI: &[&str] = &["main", "playlist", "window", "dialog", "help", "outputs", "text"];

/// What a command-line key asks the player to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Transport {
    TogglePause,
    Pause,
    Play,
    Stop,
    Next,
    Previous,
    CycleRepeat,
    ToggleShuffle,
}

/// One line from the command line, after the keymap has named it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Send(Transport),
    /// Seek by this many seconds. Negative is backward.
    SeekBySecs(i32),
    ShowPosition,
    Quit,
    /// The contract names this action. The core cannot do it yet.
    Unavailable(&'static str),
    Unknown,
}

#[derive(Debug)]
struct Binding {
    front: String,
    context: String,
    letters: String,
    keys: Vec<String>,
    action: String,
    help: String,
    seek_secs: Option<u32>,
    available: bool,
    confirm_if_playing: bool,
}

#[derive(Debug)]
struct Keymap {
    cli_note: String,
    single_key_shortcuts: bool,
    bindings: Vec<Binding>,
}

#[derive(Default)]
struct PartialBinding {
    at: usize,
    front: Option<String>,
    context: Option<String>,
    letters: Option<String>,
    keys: Option<Vec<String>>,
    action: Option<String>,
    help: Option<String>,
    seek_secs: Option<u32>,
    available: Option<bool>,
    confirm: Option<String>,
}

enum Value {
    String(String),
    Bool(bool),
    Int(u32),
    Array(Vec<String>),
}

fn map() -> Result<&'static Keymap, String> {
    static PARSED: OnceLock<Result<Keymap, String>> = OnceLock::new();
    PARSED.get_or_init(|| parse(KEYMAP)).as_ref().map_err(Clone::clone)
}

/// The command-line key list, in table order, for the unknown-key line and the docs.
pub(crate) fn plain_list() -> Result<String, String> {
    Ok(phrase(map()?, "cli", false))
}

/// What `line` means on the command line. The table is the only key list.
pub(crate) fn interpret(line: &str) -> Result<Step, String> {
    let key = token(line);
    match find_in(map()?, "cli", "main", true, &key)? {
        None => Ok(Step::Unknown),
        Some(binding) => step(binding),
    }
}

fn token(line: &str) -> String {
    let trimmed = line.trim();
    if !trimmed.is_empty() {
        trimmed.to_string()
    } else if line.contains(' ') {
        "space".to_string()
    } else {
        "enter".to_string()
    }
}

fn step(binding: &Binding) -> Result<Step, String> {
    if !binding.available {
        return match binding.action.as_str() {
            "repeat" => Ok(Step::Unavailable("repeat")),
            "shuffle" => Ok(Step::Unavailable("shuffle")),
            other => Err(format!("keymap.toml: {other} is marked unavailable with no message")),
        };
    }
    Ok(match binding.action.as_str() {
        "toggle-pause" => Step::Send(Transport::TogglePause),
        "pause" => Step::Send(Transport::Pause),
        "play" => Step::Send(Transport::Play),
        "stop" => Step::Send(Transport::Stop),
        "next" => Step::Send(Transport::Next),
        "previous" => Step::Send(Transport::Previous),
        "repeat" => Step::Send(Transport::CycleRepeat),
        "shuffle" => Step::Send(Transport::ToggleShuffle),
        "seek-forward" => Step::SeekBySecs(seek_secs(binding, 1)?),
        "seek-backward" => Step::SeekBySecs(seek_secs(binding, -1)?),
        "quit" => Step::Quit,
        "position" => Step::ShowPosition,
        other => return Err(format!("keymap.toml: the command line has no command for {other}")),
    })
}

fn seek_secs(binding: &Binding, sign: i32) -> Result<i32, String> {
    let Some(secs) = binding.seek_secs else {
        return Err(format!("keymap.toml: {} has no seek_secs", binding.action));
    };
    let secs = i32::try_from(secs).map_err(|_| format!("keymap.toml: seek_secs {secs} does not fit"))?;
    Ok(sign * secs)
}

fn find_in<'a>(
    map: &'a Keymap,
    front: &str,
    focus: &str,
    letters_on: bool,
    key: &str,
) -> Result<Option<&'a Binding>, String> {
    let mut best: Option<(u8, &Binding)> = None;
    for binding in &map.bindings {
        if binding.front != front
            || !binding.keys.iter().any(|k| k == key)
            || !letters_match(&binding.letters, letters_on)
        {
            continue;
        }
        let Some(rank) = context_rank(&binding.context, focus) else { continue };
        match best {
            Some((old, other)) if old == rank => {
                return Err(format!(
                    "keymap.toml: {front} {focus} {key} is both {} and {}",
                    other.action, binding.action
                ));
            }
            Some((old, _)) if old < rank => {}
            _ => best = Some((rank, binding)),
        }
    }
    Ok(best.map(|(_, binding)| binding))
}

/// Exact context, then `window` when no text field or dialog is up, then `any`.
fn context_rank(binding: &str, focus: &str) -> Option<u8> {
    if binding == focus {
        Some(0)
    } else if binding == "window" && matches!(focus, "main" | "playlist" | "window") {
        Some(1)
    } else if binding == "any" {
        Some(2)
    } else {
        None
    }
}

fn letters_match(letters: &str, on: bool) -> bool {
    match letters {
        "any" => true,
        "on" => on,
        "off" => !on,
        _ => false,
    }
}

fn phrase(map: &Keymap, front: &str, markdown: bool) -> String {
    map.bindings
        .iter()
        .filter(|b| b.front == front && b.action != "character")
        .map(|b| format!("{} {}", key_list(b, markdown), help_words(b)))
        .collect::<Vec<_>>()
        .join(", ")
}

fn key_list(binding: &Binding, markdown: bool) -> String {
    binding
        .keys
        .iter()
        .map(|key| {
            let shown = display(key);
            if markdown { format!("`{shown}`") } else { shown }
        })
        .collect::<Vec<_>>()
        .join(" or ")
}

fn help_words(binding: &Binding) -> String {
    let mut text = match binding.seek_secs {
        Some(secs) => format!("{} {secs} s", binding.help),
        None => binding.help.clone(),
    };
    if !binding.available {
        text.push_str(" (not available yet)");
    }
    text
}

fn display(key: &str) -> String {
    key.split('+').map(display_one).collect::<Vec<_>>().join("+")
}

fn display_one(key: &str) -> String {
    if let Some(n) = key.strip_prefix('f') {
        if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) {
            return format!("F{n}");
        }
    }
    match key {
        "space" => "Space",
        "enter" => "Enter",
        "esc" => "Esc",
        "backspace" => "Backspace",
        "delete" => "Delete",
        "insert" => "Insert",
        "up" => "Up",
        "down" => "Down",
        "left" => "Left",
        "right" => "Right",
        "return" => "Return",
        "ctrl" => "Ctrl",
        "shift" => "Shift",
        "alt" => "Alt",
        other => other,
    }
    .to_string()
}

/// One binding the keymap names for a key on a front.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Action {
    /// The action name from the table.
    pub action: String,
    /// Seconds for a seek action.
    pub seek_secs: Option<u32>,
    /// Quit asks first while audio is playing.
    pub confirm_if_playing: bool,
}

/// What `key` does on `front` while `focus` is active. The table is the only key list.
pub(crate) fn lookup(
    front: &str,
    focus: &str,
    letters_on: bool,
    key: &str,
) -> Result<Option<Action>, String> {
    Ok(find_in(map()?, front, focus, letters_on, key)?.map(|binding| Action {
        action: binding.action.clone(),
        seek_secs: binding.seek_secs,
        confirm_if_playing: binding.confirm_if_playing,
    }))
}

/// Help for one front: one line per binding, then the command-line note on the terminal
/// and the skin shortcut list.
pub(crate) fn overlay(front: &str) -> Result<String, String> {
    let map = map()?;
    let mut lines: Vec<String> = map
        .bindings
        .iter()
        .filter(|b| b.front == front && b.action != "character")
        .map(overlay_line)
        .collect();
    if front == "tui" || front == "skin" {
        lines.push(map.cli_note.clone());
    }
    Ok(lines.join("\n"))
}

fn overlay_line(binding: &Binding) -> String {
    let mut line = format!("{}  {}", key_list(binding, false), help_words(binding));
    if binding.context != "any" {
        line.push_str(&format!(" [{}]", binding.context));
    }
    match binding.letters.as_str() {
        "on" => line.push_str(" (single-key shortcuts on)"),
        "off" => line.push_str(" (single-key shortcuts off)"),
        _ => {}
    }
    if binding.confirm_if_playing {
        line.push_str(" (asks first if playing)");
    }
    line
}

fn parse(text: &str) -> Result<Keymap, String> {
    let mut map = Keymap { cli_note: String::new(), single_key_shortcuts: false, bindings: Vec::new() };
    let mut current: Option<PartialBinding> = None;
    for (index, raw) in text.lines().enumerate() {
        let line_no = index + 1;
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if line == "[[binding]]" {
            if let Some(partial) = current.take() {
                map.bindings.push(finish(partial)?);
            }
            current = Some(PartialBinding { at: line_no, ..PartialBinding::default() });
            continue;
        }
        let (key, value) = split_eq(line, line_no)?;
        if let Some(partial) = current.as_mut() {
            assign(partial, key, value, line_no)?;
        } else {
            assign_top(&mut map, key, value, line_no)?;
        }
    }
    if let Some(partial) = current {
        map.bindings.push(finish(partial)?);
    }
    validate(&map)?;
    Ok(map)
}

fn split_eq(line: &str, line_no: usize) -> Result<(&str, &str), String> {
    let (key, value) = line.split_once('=').ok_or_else(|| fault(line_no, "expected key = value"))?;
    let key = key.trim();
    if key.is_empty() {
        return Err(fault(line_no, "missing key"));
    }
    Ok((key, value.trim()))
}

fn assign_top(map: &mut Keymap, key: &str, value: &str, line_no: usize) -> Result<(), String> {
    match key {
        "cli_note" => {
            if !map.cli_note.is_empty() {
                return Err(fault(line_no, "cli_note is set twice"));
            }
            map.cli_note = expect_string(value, line_no)?;
        }
        "single_key_shortcuts" => {
            if map.single_key_shortcuts {
                return Err(fault(line_no, "single_key_shortcuts is set twice"));
            }
            map.single_key_shortcuts = expect_bool(value, line_no)?;
            if !map.single_key_shortcuts {
                return Err(fault(line_no, "single_key_shortcuts must default to on"));
            }
        }
        other => return Err(fault(line_no, &format!("unknown field {other}"))),
    }
    Ok(())
}

fn assign(partial: &mut PartialBinding, key: &str, value: &str, line_no: usize) -> Result<(), String> {
    match key {
        "front" => {
            partial.front =
                Some(once(partial.front.as_ref(), "front", line_no, expect_string(value, line_no)?)?)
        }
        "context" => {
            partial.context =
                Some(once(partial.context.as_ref(), "context", line_no, expect_string(value, line_no)?)?);
        }
        "letters" => {
            partial.letters =
                Some(once(partial.letters.as_ref(), "letters", line_no, expect_string(value, line_no)?)?);
        }
        "keys" => {
            partial.keys = Some(once(partial.keys.as_ref(), "keys", line_no, expect_array(value, line_no)?)?)
        }
        "action" => {
            partial.action =
                Some(once(partial.action.as_ref(), "action", line_no, expect_string(value, line_no)?)?);
        }
        "help" => {
            partial.help = Some(once(partial.help.as_ref(), "help", line_no, expect_string(value, line_no)?)?)
        }
        "seek_secs" => {
            partial.seek_secs =
                Some(once(partial.seek_secs.as_ref(), "seek_secs", line_no, expect_int(value, line_no)?)?);
        }
        "available" => {
            partial.available =
                Some(once(partial.available.as_ref(), "available", line_no, expect_bool(value, line_no)?)?);
        }
        "confirm" => {
            partial.confirm =
                Some(once(partial.confirm.as_ref(), "confirm", line_no, expect_string(value, line_no)?)?);
        }
        other => return Err(fault(line_no, &format!("unknown field {other}"))),
    }
    Ok(())
}

fn once<T>(previous: Option<&T>, name: &str, line_no: usize, value: T) -> Result<T, String> {
    if previous.is_some() { Err(fault(line_no, &format!("{name} is set twice"))) } else { Ok(value) }
}

fn finish(partial: PartialBinding) -> Result<Binding, String> {
    let at = partial.at;
    let keys = partial.keys.ok_or_else(|| fault(at, "missing keys"))?;
    if keys.is_empty() {
        return Err(fault(at, "keys is empty"));
    }
    let confirm = partial.confirm.unwrap_or_default();
    let confirm_if_playing = match confirm.as_str() {
        "" => false,
        "if-playing" => true,
        _ => return Err(fault(at, "confirm must be if-playing")),
    };
    Ok(Binding {
        front: partial.front.ok_or_else(|| fault(at, "missing front"))?,
        context: partial.context.unwrap_or_else(|| "any".to_string()),
        letters: partial.letters.unwrap_or_else(|| "any".to_string()),
        keys,
        action: partial.action.ok_or_else(|| fault(at, "missing action"))?,
        help: partial.help.ok_or_else(|| fault(at, "missing help"))?,
        seek_secs: partial.seek_secs,
        available: partial.available.unwrap_or(true),
        confirm_if_playing,
    })
}

fn validate(map: &Keymap) -> Result<(), String> {
    if map.cli_note.is_empty() {
        return Err("keymap.toml: cli_note is empty".to_string());
    }
    if !map.single_key_shortcuts {
        return Err("keymap.toml: single_key_shortcuts must default to on".to_string());
    }
    let mut slots: HashSet<(&str, &str, &str, &str)> = HashSet::new();
    for binding in &map.bindings {
        check_binding(binding)?;
        for key in &binding.keys {
            if !slots.insert((&binding.front, &binding.context, &binding.letters, key)) {
                return Err(format!(
                    "keymap.toml: duplicate {} {} {} {key}",
                    binding.front, binding.context, binding.letters
                ));
            }
        }
    }
    for binding in &map.bindings {
        for focus in FOCI {
            for letters_on in [true, false] {
                for key in &binding.keys {
                    find_in(map, &binding.front, focus, letters_on, key)?;
                }
            }
        }
    }
    Ok(())
}

fn check_binding(binding: &Binding) -> Result<(), String> {
    known("front", &binding.front, FRONTS)?;
    known("context", &binding.context, CONTEXTS)?;
    known("letters", &binding.letters, LETTERS)?;
    known("action", &binding.action, ACTIONS)?;
    if binding.help.is_empty() {
        return Err(format!("keymap.toml: {} {} has empty help", binding.front, binding.action));
    }
    let mut keys = HashSet::new();
    for key in &binding.keys {
        if !key_chars(key) || !keys.insert(key.as_str()) {
            return Err(format!("keymap.toml: bad key {key:?} on {} {}", binding.front, binding.action));
        }
    }
    let seek = binding.action == "seek-forward" || binding.action == "seek-backward";
    if binding.front == "cli" {
        known("command-line action", &binding.action, CLI_ACTIONS)?;
        if binding.context != "any" || binding.letters != "any" {
            return Err(format!(
                "keymap.toml: command-line {} cannot set context or letters",
                binding.action
            ));
        }
        if seek && binding.seek_secs.is_none() {
            return Err(format!("keymap.toml: command-line {} needs seek_secs", binding.action));
        }
    }
    if !seek && binding.seek_secs.is_some() {
        return Err(format!("keymap.toml: {} is not a seek and has seek_secs", binding.action));
    }
    if binding.seek_secs.is_some_and(|secs| secs == 0 || secs > 86_400) {
        return Err("keymap.toml: seek_secs must be from 1 to 86400".to_string());
    }
    Ok(())
}

fn known(what: &str, value: &str, allowed: &[&str]) -> Result<(), String> {
    if allowed.contains(&value) { Ok(()) } else { Err(format!("keymap.toml: unknown {what} {value}")) }
}

fn key_chars(key: &str) -> bool {
    !key.is_empty()
        && key.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '?' | ',' | '.' | '/' | '-'))
}

fn expect_string(value: &str, line_no: usize) -> Result<String, String> {
    match parse_value(value, line_no)? {
        Value::String(text) => Ok(text),
        _ => Err(fault(line_no, "expected a string")),
    }
}

fn expect_bool(value: &str, line_no: usize) -> Result<bool, String> {
    match parse_value(value, line_no)? {
        Value::Bool(flag) => Ok(flag),
        _ => Err(fault(line_no, "expected true or false")),
    }
}

fn expect_int(value: &str, line_no: usize) -> Result<u32, String> {
    match parse_value(value, line_no)? {
        Value::Int(number) => Ok(number),
        _ => Err(fault(line_no, "expected an integer")),
    }
}

fn expect_array(value: &str, line_no: usize) -> Result<Vec<String>, String> {
    match parse_value(value, line_no)? {
        Value::Array(items) => Ok(items),
        _ => Err(fault(line_no, "expected an array of strings")),
    }
}

fn parse_value(value: &str, line_no: usize) -> Result<Value, String> {
    if let Some(text) = quoted(value, line_no)? {
        return Ok(Value::String(text));
    }
    match value {
        "true" => Ok(Value::Bool(true)),
        "false" => Ok(Value::Bool(false)),
        _ if value.starts_with('[') => Ok(Value::Array(parse_array(value, line_no)?)),
        _ => Ok(Value::Int(value.parse().map_err(|_| fault(line_no, "expected a value"))?)),
    }
}

fn parse_array(value: &str, line_no: usize) -> Result<Vec<String>, String> {
    let mut rest = value.strip_prefix('[').ok_or_else(|| fault(line_no, "bad array"))?.trim_start();
    let mut items = Vec::new();
    if rest.starts_with(']') {
        return Ok(items);
    }
    loop {
        let (text, after) = take_string(rest.trim_start(), line_no)?;
        items.push(text);
        rest = after.trim_start();
        if let Some(tail) = rest.strip_prefix(',') {
            rest = tail.trim_start();
            continue;
        }
        if rest == "]" {
            return Ok(items);
        }
        return Err(fault(line_no, "bad array"));
    }
}

/// A double-quoted string, or `None` when `value` is not quoted.
fn quoted(value: &str, line_no: usize) -> Result<Option<String>, String> {
    if !value.starts_with('"') {
        return Ok(None);
    }
    let (text, after) = take_string(value, line_no)?;
    if !after.is_empty() {
        return Err(fault(line_no, "trailing junk after a string"));
    }
    Ok(Some(text))
}

/// One double-quoted string and the text that follows it.
fn take_string(value: &str, line_no: usize) -> Result<(String, &str), String> {
    let Some(rest) = value.strip_prefix('"') else { return Err(fault(line_no, "expected a string")) };
    let mut out = String::new();
    let mut chars = rest.char_indices();
    while let Some((index, c)) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some((_, '\\')) => out.push('\\'),
                Some((_, '"')) => out.push('"'),
                Some((_, 'n')) => out.push('\n'),
                _ => return Err(fault(line_no, "bad escape")),
            },
            '"' => return Ok((out, &rest[index + 1..])),
            _ => out.push(c),
        }
    }
    Err(fault(line_no, "unterminated string"))
}

fn strip_comment(line: &str) -> &str {
    let mut in_string = false;
    let mut escape = false;
    for (index, c) in line.char_indices() {
        if in_string {
            if escape {
                escape = false;
            } else if c == '\\' {
                escape = true;
            } else if c == '"' {
                in_string = false;
            }
        } else if c == '"' {
            in_string = true;
        } else if c == '#' {
            return &line[..index];
        }
    }
    line
}

fn fault(line_no: usize, message: &str) -> String {
    format!("keymap.toml:{line_no}: {message}")
}

#[cfg(test)]
mod tests {
    use super::{
        Binding, KEYMAP, Step, Transport, find_in, interpret, key_list, map, overlay, parse, phrase,
    };

    fn loaded() -> &'static super::Keymap {
        map().unwrap_or_else(|e| panic!("{e}"))
    }

    fn found(front: &str, focus: &str, letters_on: bool, key: &str) -> Option<&'static Binding> {
        find_in(loaded(), front, focus, letters_on, key).unwrap_or_else(|e| panic!("{e}"))
    }

    fn action(front: &str, focus: &str, letters_on: bool, key: &str) -> String {
        found(front, focus, letters_on, key)
            .map(|hit| hit.action.clone())
            .unwrap_or_else(|| "NONE".to_string())
    }

    #[test]
    fn every_marker_is_one_binding() {
        let keymap = loaded();
        assert_eq!(KEYMAP.matches("[[binding]]").count(), keymap.bindings.len());
        assert!(keymap.single_key_shortcuts);
        assert_eq!(keymap.cli_note, "The command line uses b for previous and s for stop.");
    }

    #[test]
    fn command_line_matches_the_contract_and_keeps_seek() {
        let cases = [
            ("b", "previous"),
            ("z", "previous"),
            ("s", "stop"),
            ("v", "stop"),
            ("n", "next"),
            ("x", "play"),
            ("c", "pause"),
            ("p", "toggle-pause"),
            ("space", "toggle-pause"),
            ("R", "repeat"),
            ("S", "shuffle"),
            ("q", "quit"),
            ("enter", "position"),
            ("f", "seek-forward"),
            ("r", "seek-backward"),
        ];
        for (key, expected) in cases {
            assert_eq!(action("cli", "main", true, key), expected, "{key}");
        }
        assert_eq!(action("cli", "main", true, "b"), "previous");
        assert_ne!(action("cli", "main", true, "s"), "shuffle");
        let forward = found("cli", "main", true, "f").unwrap();
        let back = found("cli", "main", true, "r").unwrap();
        assert_eq!(forward.seek_secs, Some(10));
        assert_eq!(back.seek_secs, Some(10));
        assert!(found("cli", "main", true, "R").unwrap().available);
        assert!(found("cli", "main", true, "S").unwrap().available);
    }

    #[test]
    fn command_line_dispatch_is_the_table() {
        let send = [
            ("b", Transport::Previous),
            ("z", Transport::Previous),
            ("s", Transport::Stop),
            ("v", Transport::Stop),
            ("n", Transport::Next),
            ("x", Transport::Play),
            ("c", Transport::Pause),
            ("p", Transport::TogglePause),
        ];
        for (key, transport) in send {
            assert_eq!(interpret(key).unwrap(), Step::Send(transport), "{key}");
        }
        assert_eq!(interpret(" ").unwrap(), Step::Send(Transport::TogglePause));
        assert_eq!(interpret("   ").unwrap(), Step::Send(Transport::TogglePause));
        assert_eq!(interpret("").unwrap(), Step::ShowPosition);
        assert_eq!(interpret("\t").unwrap(), Step::ShowPosition);
        assert_eq!(interpret("q").unwrap(), Step::Quit);
        assert_eq!(interpret("f").unwrap(), Step::SeekBySecs(10));
        assert_eq!(interpret("r").unwrap(), Step::SeekBySecs(-10));
        assert_eq!(interpret("R").unwrap(), Step::Send(Transport::CycleRepeat));
        assert_eq!(interpret("S").unwrap(), Step::Send(Transport::ToggleShuffle));
        assert_eq!(interpret("nope").unwrap(), Step::Unknown);
        assert_eq!(interpret("next").unwrap(), Step::Unknown);
        let keymap = loaded();
        for binding in keymap.bindings.iter().filter(|b| b.front == "cli") {
            for key in &binding.keys {
                let line = match key.as_str() {
                    "space" => " ".to_string(),
                    "enter" => String::new(),
                    other => other.to_string(),
                };
                assert_ne!(interpret(&line).unwrap(), Step::Unknown, "{key}");
            }
        }
    }

    #[test]
    fn help_text_is_the_table() {
        let keymap = loaded();
        let plain = phrase(keymap, "cli", false);
        let markdown = phrase(keymap, "cli", true);
        assert_eq!(markdown.replace('`', ""), plain);
        let readme = include_str!("../../../README.md");
        assert!(readme.contains(&markdown), "README is missing:\n{markdown}");
        let source = include_str!("main.rs");
        assert!(source.contains(&plain), "command help is missing:\n{plain}");
        for front in ["tui", "skin"] {
            let text = overlay(front).unwrap();
            let visible =
                keymap.bindings.iter().filter(|b| b.front == front && b.action != "character").count();
            assert_eq!(text.lines().count(), visible + 1, "{front}");
            assert!(text.lines().any(|line| line == keymap.cli_note), "{front}");
            for binding in keymap.bindings.iter().filter(|b| b.front == front && b.action != "character") {
                let shown = key_list(binding, false);
                assert!(text.contains(&shown), "{front} missing {shown}");
            }
        }
    }

    #[test]
    fn terminal_matches_the_contract() {
        for (key, expected) in
            [("z", "previous"), ("x", "play"), ("c", "pause"), ("v", "stop"), ("b", "next")]
        {
            assert_eq!(action("tui", "main", true, key), expected, "{key}");
            assert_eq!(action("tui", "playlist", true, key), expected, "{key}");
            assert_eq!(action("tui", "main", false, key), "NONE", "{key} should be off");
        }
        assert_eq!(action("tui", "main", true, "s"), "shuffle");
        assert_eq!(action("tui", "main", true, "r"), "repeat");
        assert_eq!(action("tui", "main", true, "space"), "toggle-pause");
        assert_eq!(action("tui", "main", true, "p"), "toggle-pause");
        assert_eq!(action("tui", "main", false, "ctrl+shift+b"), "next");
        assert_eq!(action("tui", "main", false, "ctrl+shift+c"), "pause");
        assert_eq!(action("tui", "playlist", false, "ctrl+left"), "seek-backward");
        assert_eq!(action("tui", "main", true, "ctrl+right"), "seek-forward");
        assert_eq!(found("tui", "main", true, "ctrl+left").unwrap().seek_secs, Some(10));
        assert_eq!(found("tui", "main", true, "ctrl+right").unwrap().seek_secs, Some(10));
        assert_eq!(action("tui", "main", false, "ctrl+up"), "volume-up");
        assert_eq!(action("tui", "main", true, "ctrl+down"), "volume-down");
        assert_eq!(action("tui", "main", true, "ctrl+space"), "mark");
        assert_eq!(action("tui", "main", true, "insert"), "mark");
        let quit = found("tui", "main", true, "q").unwrap();
        assert_eq!(quit.action, "quit");
        assert!(quit.confirm_if_playing);
        assert_eq!(action("tui", "main", false, "q"), "NONE");
        let now = found("tui", "dialog", false, "f10").unwrap();
        assert_eq!(now.action, "quit");
        assert!(!now.confirm_if_playing);
        assert_eq!(action("tui", "text", true, "ctrl+c"), "quit");
        assert_eq!(action("tui", "dialog", false, "q"), "close");
        assert_eq!(action("tui", "dialog", true, "esc"), "close");
        assert_eq!(action("tui", "help", true, "q"), "close-help");
        assert_eq!(action("tui", "help", true, "?"), "close-help");
        assert_eq!(action("tui", "help", false, "f1"), "close-help");
        assert_eq!(action("tui", "text", true, "q"), "character");
        assert_eq!(action("tui", "text", true, "up"), "move");
        assert_eq!(action("tui", "text", true, "enter"), "play-selected");
        assert_eq!(action("tui", "text", true, "backspace"), "erase");
        assert_eq!(action("tui", "text", true, "esc"), "close");
        assert_eq!(action("tui", "text", true, "x"), "NONE");
        assert_eq!(action("tui", "main", true, "?"), "help");
        assert_eq!(action("tui", "main", false, "f1"), "help");
        assert_eq!(action("tui", "main", true, "/"), "find");
        assert_eq!(action("tui", "main", true, "o"), "add-files");
        assert_eq!(action("tui", "main", true, "shift+l"), "add-directory");
        assert_eq!(action("tui", "main", true, "h"), "move");
        assert_eq!(action("tui", "main", false, "left"), "move");
        assert_eq!(action("tui", "main", true, "delete"), "remove");
        assert_eq!(action("tui", "main", true, "f8"), "remove");
        assert_eq!(action("tui", "playlist", true, "enter"), "play-selected");
        assert_eq!(action("tui", "main", true, "f2"), "preferences");
        assert_eq!(action("tui", "main", true, "f3"), "file-info");
        assert_eq!(action("tui", "main", true, "f9"), "menu");
        assert_eq!(action("tui", "main", true, "ctrl+a"), "select-all");
        assert_eq!(action("tui", "main", true, "ctrl+u"), "clear-marks");
        assert_eq!(action("tui", "playlist", true, "u"), "outputs");
        assert_eq!(action("tui", "outputs", true, "enter"), "choose-output");
        assert_eq!(action("tui", "outputs", true, "down"), "move");
        assert_eq!(action("tui", "outputs", true, "u"), "close");
        assert_eq!(action("tui", "outputs", true, "f10"), "quit");
        assert_eq!(action("tui", "outputs", true, "b"), "NONE");
    }

    #[test]
    fn skin_matches_the_contract() {
        for (key, expected) in
            [("z", "previous"), ("x", "play"), ("c", "pause"), ("v", "stop"), ("b", "next")]
        {
            assert_eq!(action("skin", "main", true, key), expected, "{key}");
            assert_eq!(action("skin", "playlist", true, key), expected, "{key}");
            assert_eq!(action("skin", "text", true, key), "NONE", "{key} in a text field");
        }
        assert_eq!(action("skin", "main", true, "s"), "shuffle");
        assert_eq!(action("skin", "main", true, "r"), "repeat");
        assert_eq!(action("skin", "main", true, "space"), "toggle-pause");
        assert_eq!(action("skin", "main", false, "space"), "NONE");
        assert_eq!(action("skin", "main", false, "ctrl+space"), "toggle-pause");
        assert_eq!(action("skin", "playlist", false, "ctrl+shift+z"), "previous");
        assert_eq!(action("skin", "main", false, "b"), "NONE");
        assert_eq!(action("skin", "main", true, "l"), "add-file");
        assert_eq!(action("skin", "main", true, "ctrl+l"), "add-location");
        assert_eq!(action("skin", "main", true, "shift+l"), "add-directory");
        assert_eq!(action("skin", "playlist", true, "insert"), "add-directory");
        assert_eq!(action("skin", "main", true, "insert"), "NONE");
        assert_eq!(action("skin", "main", true, "ctrl+o"), "add-files");
        assert_eq!(action("skin", "main", true, "ctrl+shift+o"), "open-playlist");
        assert_eq!(action("skin", "main", true, "ctrl+n"), "new-playlist");
        assert_eq!(action("skin", "main", true, "ctrl+s"), "save-playlist");
        assert_eq!(action("skin", "main", true, "ctrl+v"), "paste");
        assert_eq!(action("skin", "main", true, "ctrl+shift+."), "stop-after");
        assert_eq!(action("skin", "main", true, "shift+v"), "fade-out");
        assert_eq!(action("skin", "main", false, "shift+v"), "NONE");
        assert_eq!(action("skin", "playlist", true, "delete"), "remove");
        assert_eq!(action("skin", "main", true, "f8"), "NONE");
        assert_eq!(action("skin", "main", true, "ctrl+delete"), "crop");
        assert_eq!(action("skin", "main", true, "ctrl+shift+delete"), "clear-playlist");
        assert_eq!(action("skin", "main", true, "ctrl+a"), "select-all");
        assert_eq!(action("skin", "main", true, "ctrl+i"), "invert-selection");
        assert_eq!(action("skin", "playlist", true, "enter"), "play-selected");
        assert_eq!(action("skin", "playlist", true, "ctrl+shift+up"), "move-rows-up");
        assert_eq!(action("skin", "playlist", false, "ctrl+shift+down"), "move-rows-down");
        assert_eq!(action("skin", "playlist", true, "alt+up"), "move-rows-up");
        assert_eq!(action("skin", "playlist", false, "alt+down"), "NONE");
        assert_eq!(action("skin", "main", true, "f3"), "file-info");
        assert_eq!(action("skin", "main", true, "alt+return"), "file-info");
        assert_eq!(action("skin", "main", true, "alt+3"), "file-info");
        assert_eq!(action("skin", "main", false, "alt+3"), "NONE");
        assert_eq!(action("skin", "main", true, "left"), "seek-backward");
        assert_eq!(action("skin", "main", true, "right"), "seek-forward");
        assert_eq!(action("skin", "main", true, "up"), "volume-up");
        assert_eq!(action("skin", "main", true, "down"), "volume-down");
        assert_eq!(action("skin", "main", false, "left"), "move-focus");
        assert_eq!(action("skin", "playlist", true, "left"), "move");
        assert_eq!(action("skin", "playlist", false, "down"), "move");
        assert_eq!(action("skin", "main", false, "ctrl+left"), "seek-backward");
        assert_eq!(action("skin", "playlist", true, "ctrl+right"), "seek-forward");
        assert_eq!(action("skin", "main", false, "ctrl+up"), "volume-up");
        assert_eq!(action("skin", "playlist", false, "ctrl+down"), "volume-down");
        assert_eq!(action("skin", "dialog", true, "ctrl+q"), "quit");
        assert_eq!(action("skin", "main", true, "ctrl+w"), "close");
        assert_eq!(action("skin", "main", true, "f1"), "help");
        assert_eq!(action("skin", "main", true, "ctrl+?"), "shortcut-list");
        assert_eq!(action("skin", "main", true, "ctrl+,"), "preferences");
        assert_eq!(action("skin", "main", true, "ctrl+f"), "jump-to-file");
        assert_eq!(action("skin", "main", true, "f9"), "side-pane");
        assert_eq!(action("skin", "dialog", true, "f10"), "menu");
        assert_eq!(action("skin", "dialog", true, "esc"), "close");
        assert_eq!(action("skin", "main", true, "f10"), "menu");
        assert_eq!(action("skin", "main", true, "u"), "outputs");
        assert_eq!(action("skin", "outputs", true, "up"), "move");
        assert_eq!(action("skin", "outputs", true, "enter"), "choose-output");
        assert_eq!(action("skin", "outputs", true, "esc"), "close");
    }

    #[test]
    fn section_and_function_keys_stay_free() {
        for front in ["cli", "tui", "skin"] {
            for focus in ["main", "playlist", "window"] {
                for key in ["1", "2", "3", "4", "5", "f5", "f6", "f7"] {
                    assert_eq!(action(front, focus, true, key), "NONE", "{front} {focus} {key}");
                }
            }
        }
    }

    #[test]
    fn parser_keeps_a_hash_inside_a_string_and_rejects_a_bad_table() {
        let ok = "\
cli_note = \"The command line uses b for previous and s for stop.\"
single_key_shortcuts = true
[[binding]]
front = \"cli\"
keys = [\"q\"]
action = \"quit\"
help = \"quit # stays\"
";
        let keymap = parse(ok).unwrap();
        assert_eq!(keymap.bindings[0].help, "quit # stays");
        assert!(parse("cli_note = \"x\"\nsingle_key_shortcuts = false\n").is_err());
        let dup = "\
cli_note = \"n\"
single_key_shortcuts = true
[[binding]]
front = \"cli\"
keys = [\"q\"]
action = \"quit\"
help = \"quit\"
[[binding]]
front = \"cli\"
keys = [\"q\"]
action = \"stop\"
help = \"stop\"
";
        assert!(parse(dup).is_err());
    }

    #[test]
    fn overlay_line_names_the_binding_keys() {
        let keymap = loaded();
        let sample: &Binding =
            keymap.bindings.iter().find(|b| b.front == "skin" && b.action == "paste").unwrap();
        assert_eq!(key_list(sample, false), "Ctrl+v");
    }
}
