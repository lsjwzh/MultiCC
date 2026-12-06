use crate::error::{MbError, MbResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

pub const MOD_ALT: u32 = 1;
pub const MOD_CTRL: u32 = 2;
pub const MOD_META: u32 = 4;
pub const MOD_SHIFT: u32 = 8;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Chord {
    pub key: String,
    pub code: String,
    pub modifiers: u32,
    #[serde(rename = "virtualKeyCode")]
    pub virtual_key_code: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commands: Option<Vec<String>>,
}

struct KeySpec {
    name: &'static str,
    key: &'static str,
    code: &'static str,
    vk: u32,
    text: Option<&'static str>,
}

const KEY_TABLE: &[KeySpec] = &[
    KeySpec {
        name: "Enter",
        key: "Enter",
        code: "Enter",
        vk: 13,
        text: Some("\r"),
    },
    KeySpec {
        name: "Tab",
        key: "Tab",
        code: "Tab",
        vk: 9,
        text: Some("\t"),
    },
    KeySpec {
        name: "Escape",
        key: "Escape",
        code: "Escape",
        vk: 27,
        text: None,
    },
    KeySpec {
        name: "Backspace",
        key: "Backspace",
        code: "Backspace",
        vk: 8,
        text: None,
    },
    KeySpec {
        name: "Delete",
        key: "Delete",
        code: "Delete",
        vk: 46,
        text: None,
    },
    KeySpec {
        name: "ArrowUp",
        key: "ArrowUp",
        code: "ArrowUp",
        vk: 38,
        text: None,
    },
    KeySpec {
        name: "ArrowDown",
        key: "ArrowDown",
        code: "ArrowDown",
        vk: 40,
        text: None,
    },
    KeySpec {
        name: "ArrowLeft",
        key: "ArrowLeft",
        code: "ArrowLeft",
        vk: 37,
        text: None,
    },
    KeySpec {
        name: "ArrowRight",
        key: "ArrowRight",
        code: "ArrowRight",
        vk: 39,
        text: None,
    },
    KeySpec {
        name: "Home",
        key: "Home",
        code: "Home",
        vk: 36,
        text: None,
    },
    KeySpec {
        name: "End",
        key: "End",
        code: "End",
        vk: 35,
        text: None,
    },
    KeySpec {
        name: "PageUp",
        key: "PageUp",
        code: "PageUp",
        vk: 33,
        text: None,
    },
    KeySpec {
        name: "PageDown",
        key: "PageDown",
        code: "PageDown",
        vk: 34,
        text: None,
    },
    KeySpec {
        name: "Space",
        key: " ",
        code: "Space",
        vk: 32,
        text: Some(" "),
    },
    KeySpec {
        name: "F1",
        key: "F1",
        code: "F1",
        vk: 112,
        text: None,
    },
    KeySpec {
        name: "F2",
        key: "F2",
        code: "F2",
        vk: 113,
        text: None,
    },
    KeySpec {
        name: "F3",
        key: "F3",
        code: "F3",
        vk: 114,
        text: None,
    },
    KeySpec {
        name: "F4",
        key: "F4",
        code: "F4",
        vk: 115,
        text: None,
    },
    KeySpec {
        name: "F5",
        key: "F5",
        code: "F5",
        vk: 116,
        text: None,
    },
    KeySpec {
        name: "F6",
        key: "F6",
        code: "F6",
        vk: 117,
        text: None,
    },
    KeySpec {
        name: "F7",
        key: "F7",
        code: "F7",
        vk: 118,
        text: None,
    },
    KeySpec {
        name: "F8",
        key: "F8",
        code: "F8",
        vk: 119,
        text: None,
    },
    KeySpec {
        name: "F9",
        key: "F9",
        code: "F9",
        vk: 120,
        text: None,
    },
    KeySpec {
        name: "F10",
        key: "F10",
        code: "F10",
        vk: 121,
        text: None,
    },
    KeySpec {
        name: "F11",
        key: "F11",
        code: "F11",
        vk: 122,
        text: None,
    },
    KeySpec {
        name: "F12",
        key: "F12",
        code: "F12",
        vk: 123,
        text: None,
    },
];

fn lookup_named(raw: &str) -> Option<&'static KeySpec> {
    if let Some(s) = KEY_TABLE.iter().find(|s| s.name == raw) {
        return Some(s);
    }
    let mut chars = raw.chars();
    let first = chars.next()?;
    let title = format!("{}{}", first.to_uppercase(), chars.as_str().to_lowercase());
    KEY_TABLE.iter().find(|s| s.name == title)
}

fn command_key(lower: &str) -> Option<&'static str> {
    match lower {
        "a" => Some("selectAll"),
        "c" => Some("copy"),
        "v" => Some("paste"),
        "x" => Some("cut"),
        "z" => Some("undo"),
        _ => None,
    }
}

pub fn parse_chord(input: &str) -> MbResult<Chord> {
    parse_chord_for_platform(input, cfg!(target_os = "macos"))
}

pub fn parse_chord_for_platform(input: &str, is_macos: bool) -> MbResult<Chord> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(MbError::usage(
            "press needs a key name (e.g. Enter, Meta+a)",
        ));
    }
    let parts: Vec<&str> = trimmed
        .split('+')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(MbError::usage(
            "press needs a key name (e.g. Enter, Meta+a)",
        ));
    }

    let mut modifiers = 0u32;
    let key_part = parts[parts.len() - 1];
    for &m in &parts[..parts.len() - 1] {
        match m.to_lowercase().as_str() {
            "alt" | "option" => modifiers |= MOD_ALT,
            "ctrl" | "control" => modifiers |= MOD_CTRL,
            "meta" | "cmd" | "command" => modifiers |= MOD_META,
            "shift" => modifiers |= MOD_SHIFT,
            "metaorcontrol" | "cmdorctrl" | "commandorcontrol" => {
                modifiers |= if is_macos { MOD_META } else { MOD_CTRL };
            }
            _ => {
                return Err(MbError::usage(format!(
                    "unknown modifier \"{m}\" in \"{input}\""
                )))
            }
        }
    }

    if let Some(spec) = lookup_named(key_part) {
        return Ok(Chord {
            key: spec.key.to_string(),
            code: spec.code.to_string(),
            modifiers,
            virtual_key_code: spec.vk,
            text: spec.text.map(str::to_string),
            commands: None,
        });
    }

    let chars: Vec<char> = key_part.chars().collect();
    if chars.len() == 1 {
        let ch = chars[0];
        let (code, vk) = if ch == ' ' {
            ("Space".to_string(), 32)
        } else if ch.is_ascii_alphabetic() {
            let up = ch.to_ascii_uppercase();
            (format!("Key{up}"), up as u32)
        } else if ch.is_ascii_digit() {
            (format!("Digit{ch}"), ch as u32)
        } else {
            (String::new(), 0)
        };

        let lower = ch.to_lowercase().to_string();
        if (modifiers & (MOD_CTRL | MOD_META)) != 0 {
            if let Some(cmd) = command_key(&lower) {
                return Ok(Chord {
                    key: ch.to_string(),
                    code,
                    modifiers,
                    virtual_key_code: vk,
                    text: None,
                    commands: Some(vec![cmd.to_string()]),
                });
            }
            return Ok(Chord {
                key: ch.to_string(),
                code,
                modifiers,
                virtual_key_code: vk,
                text: None,
                commands: None,
            });
        }

        let text = if (modifiers & MOD_SHIFT) != 0 && ch.is_ascii_alphabetic() {
            ch.to_ascii_uppercase().to_string()
        } else {
            ch.to_string()
        };
        let key = text.clone();
        return Ok(Chord {
            key,
            code,
            modifiers,
            virtual_key_code: vk,
            text: Some(text),
            commands: None,
        });
    }

    Err(MbError::usage(format!(
        "unknown key \"{key_part}\" in \"{input}\""
    )))
}

pub fn key_event_params(chord: &Chord, event_type: &str) -> Value {
    let mut map = Map::new();
    map.insert("type".into(), json!(event_type));
    map.insert("modifiers".into(), json!(chord.modifiers));
    map.insert("key".into(), json!(chord.key));
    map.insert("code".into(), json!(chord.code));
    map.insert(
        "windowsVirtualKeyCode".into(),
        json!(chord.virtual_key_code),
    );
    map.insert("nativeVirtualKeyCode".into(), json!(chord.virtual_key_code));
    if event_type == "keyDown" || event_type == "char" {
        if let Some(ref t) = chord.text {
            map.insert("text".into(), json!(t));
        }
        if let Some(ref cmds) = chord.commands {
            map.insert("commands".into(), json!(cmds));
        }
        if chord.commands.is_none() && chord.modifiers == 0 {
            map.insert(
                "unmodifiedText".into(),
                json!(chord.text.as_deref().unwrap_or("")),
            );
        }
    }
    Value::Object(map)
}
