//! Read-only device panel formatting. Port of app.py format_device_panel
//! (M-027): trait paths and resource IDs validated by cloud exploration
//! M-011. Ids/URLs/secrets are never shown.

use serde_json::Value;
use std::collections::HashMap;

pub const TRAIT_LABELS: &[(&str, &str)] = &[
    ("1.147.32969", "Низкий заряд батареи"),
    ("1.147.33089", "Режим питания"),
    ("1.171.20119", "Wi-Fi RSSI"),
    ("2.136.32930", "Статус камеры"),
    ("2.170.32928", "Событие кнопки звонка"),
    ("2.170.32960", "Громкость звонка"),
];

pub const SETTING_LABELS: &[(&str, &str)] = &[
    ("14.1.1000", "Громкость тревоги"),
    ("14.2.1000", "Громкость звонка (настройка)"),
    ("14.65.85", "Громкость камеры"),
    ("14.125.85", "Запланированный сон"),
    ("4.138.85", "Запись видео звонка"),
    ("4.154.85", "Уведомления звонка"),
    ("4.54.85", "Видео при распознавании лиц"),
    ("4.55.85", "Push при распознавании лиц"),
    ("4.66.85", "Антивандальная тревога"),
    ("4.67.85", "Тревога высокой температуры"),
    ("4.68.85", "Тревога низкой температуры"),
    ("4.86.85", "Запись видео по PIR"),
    ("4.90.85", "Видео при демонтаже"),
];

pub const EVENT_RIDS: &[(&str, &str)] = &[
    ("13.9.85", "Событие 13.9.85"),
    ("13.10.85", "Событие 13.10.85"),
    ("13.11.85", "Событие 13.11.85"),
    ("13.12.85", "Событие 13.12.85"),
    ("13.95.85", "Событие 13.95.85"),
];

pub const EVENT_TEXTS: &[(&str, &str)] = &[
    ("13.9.85", "Обнаружено движение"),
    ("13.10.85", "Кто-то у двери"),
    ("13.11.85", "Обнаружено лицо"),
    ("13.12.85", "Тревога: демонтаж устройства"),
    // Live correlation 2026-12-12 19:41 (M-046): the phone showed a
    // face-recognition visit («Анастасия») while our toast said the
    // generic «Событие камеры» — that was this rid. Treat 13.95.85
    // as the face/visitor aggregate and mine the value for a name.
    ("13.95.85", "Распознано лицо"),
];

/// Priority for collapsing several rid changes of one physical
/// event into a single toast: named face > doorbell > tamper >
/// face > motion > generic.
pub fn event_priority(rid: &str, text: &str) -> u32 {
    if text.contains(':') && text.contains("лицо") {
        60
    } else if rid == "button_time" || text.contains("у двери") && !text.contains("лицо") {
        50
    } else if text.contains("демонтаж") {
        45
    } else if text.contains("лицо") {
        40
    } else if text.contains("движение") {
        30
    } else {
        10
    }
}

/// Classify a changed event for actions (M-053): doorbell/visitor
/// events get a clickable toast that opens the video; motion-like
/// events (motion, face, visitor, doorbell) start auto-recording.
pub fn event_flags(rid: &str, text: &str) -> (bool, bool) {
    let doorbell = rid == "button_time"
        || rid == "13.10.85"
        || text.contains("у двери")
        || text.contains("звонок");
    let motion = doorbell
        || rid == "13.9.85"
        || text.contains("движение")
        || text.contains("лицо");
    (doorbell, motion)
}

fn looks_like_name(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty()
        && s.chars().count() <= 40
        && !s.contains("http")
        && s.chars().any(|c| c.is_alphabetic())
        && !s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// Recursively mine a cloud event value for a face/person name.
/// Values arrive as plain scalars, JSON strings, or nested objects
/// depending on rid/firmware; keys seen across Aqara clients:
/// faceName, personName, nickName, name, label, userName.
fn extract_face_name(value: &Value, depth: usize) -> Option<String> {
    if depth > 4 {
        return None;
    }
    match value {
        Value::String(text) => {
            let text = text.trim();
            if text.starts_with('{') || text.starts_with('[') {
                if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                    return extract_face_name(&parsed, depth + 1);
                }
            }
            None
        }
        Value::Array(items) => items.iter().find_map(|v| extract_face_name(v, depth + 1)),
        Value::Object(map) => {
            for (k, v) in map {
                let key = k.to_lowercase();
                if (key.contains("face") || key.contains("person") || key.contains("nick")
                    || key == "name" || key.contains("username") || key.contains("label"))
                    && !key.contains("id")
                    && !key.contains("url")
                    && !key.contains("image")
                {
                    if let Some(name) = v.as_str().filter(|n| looks_like_name(n)) {
                        return Some(name.trim().to_string());
                    }
                }
            }
            map.values().find_map(|v| extract_face_name(v, depth + 1))
        }
        _ => None,
    }
}

/// Mine the value for an explicit event kind (motion/face/visitor/
/// stranger/tamper/loitering/package/pet), English or Russian.
fn extract_event_kind(value: &Value, depth: usize) -> Option<&'static str> {
    if depth > 4 {
        return None;
    }
    let haystack = match value {
        Value::String(text) => text.to_lowercase(),
        Value::Array(items) => {
            return items.iter().find_map(|v| extract_event_kind(v, depth + 1));
        }
        Value::Object(map) => {
            for (k, v) in map {
                let key = k.to_lowercase();
                if key.contains("type") || key.contains("event") || key.contains("alarm") {
                    if let Some(kind) = extract_event_kind(v, depth + 1) {
                        return Some(kind);
                    }
                }
            }
            return map.values().find_map(|v| extract_event_kind(v, depth + 1));
        }
        _ => return None,
    };
    let has = |words: &[&str]| words.iter().any(|w| haystack.contains(w));
    if has(&["stranger", "unknown face", "незнаком"]) {
        Some("Незнакомое лицо у двери")
    } else if has(&["face", "person", "visitor", "visit", "лицо", "посетител", "человек"]) {
        Some("Распознано лицо")
    } else if has(&["doorbell", "ring", "звонок", "кнопк"]) {
        Some("Кто-то у двери")
    } else if has(&["tamper", "dismantl", "демонтаж", "вскрыт"]) {
        Some("Тревога: демонтаж устройства")
    } else if has(&["loiter", "stay", "задерж", "стоит у двери"]) {
        Some("Кто-то задержался у двери")
    } else if has(&["package", "parcel", "посылк", "пакет"]) {
        Some("Обнаружена посылка у двери")
    } else if has(&["pet", "animal", "животн", "питом"]) {
        Some("Обнаружено животное")
    } else if has(&["motion", "movement", "pir", "движени"]) {
        Some("Обнаружено движение")
    } else {
        None
    }
}

/// Meaningful notification text for one changed event resource:
/// kind from the value when present, else the rid table, plus the
/// recognized face name when the cloud provides one (M-046).
pub fn event_notification_text(rid: &str, value: &Value) -> String {
    if rid == "button_time" {
        return "Кто-то у двери".into();
    }
    let base = extract_event_kind(value, 0)
        .map(|s| s.to_string())
        .or_else(|| {
            EVENT_TEXTS
                .iter()
                .find(|(r, _)| *r == rid)
                .map(|(_, t)| t.to_string())
        })
        .unwrap_or_else(|| format!("Событие камеры ({rid})"));
    match extract_face_name(value, 0) {
        Some(name) if !base.contains(&name) => format!("{base}: {name}"),
        _ => base,
    }
}

pub fn fmt_value(value: &Value) -> String {
    match value {
        Value::Null => "—".into(),
        Value::Bool(b) => if *b { "вкл" } else { "выкл" }.into(),
        Value::Number(n) => n.to_string(),
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                return "—".into();
            }
            if text.eq_ignore_ascii_case("true") {
                return "вкл".into();
            }
            if text.eq_ignore_ascii_case("false") {
                return "выкл".into();
            }
            if text.contains("http://") || text.contains("https://") {
                return "<ссылка скрыта>".into();
            }
            if text.chars().count() > 160 {
                return format!("{}…", text.chars().take(160).collect::<String>());
            }
            text.to_string()
        }
        other => other.to_string(),
    }
}

fn fmt_switch(value: &Value) -> String {
    let text = match value {
        Value::String(s) => s.trim().to_lowercase(),
        Value::Bool(b) => return if *b { "вкл" } else { "выкл" }.into(),
        Value::Number(n) => n.to_string(),
        _ => return fmt_value(value),
    };
    match text.as_str() {
        "1" | "true" | "on" => "вкл".into(),
        "0" | "false" | "off" => "выкл".into(),
        _ => fmt_value(value),
    }
}

fn pick<'a>(record: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| {
        record
            .get(k)
            .filter(|v| !v.is_null() && v.as_str() != Some(""))
    })
}

/// Build (info lines, event lines) for the device panel. Pure, testable.
pub fn format_device_panel(
    base: &Value,
    detail: &Value,
    traits: &[Value],
    settings: &HashMap<String, Value>,
    events: &HashMap<String, Value>,
) -> (Vec<String>, Vec<String>) {
    let mut merged = base.clone();
    if let (Some(dst), Some(src)) = (merged.as_object_mut(), detail.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    let mut lines = Vec::new();
    if let Some(name) = pick(&merged, &["deviceName", "name"]) {
        let model = pick(&merged, &["model"])
            .map(|m| format!(" ({})", fmt_value(m)))
            .unwrap_or_default();
        lines.push(format!("Устройство: {}{}", fmt_value(name), model));
    }
    if let Some(room) = pick(&merged, &["positionName", "roomName", "room"]) {
        lines.push(format!("Комната: {}", fmt_value(room)));
    }
    if let Some(state) = pick(&merged, &["state", "online", "status"]) {
        lines.push(format!("Состояние: {}", fmt_value(state)));
    }
    if let Some(battery) = pick(
        &merged,
        &["battery", "batteryLevel", "batteryPercent", "power", "electricQuantity"],
    ) {
        let suffix = if battery.is_number() { "%" } else { "" };
        lines.push(format!("Батарея: {}{}", fmt_value(battery), suffix));
    }
    if let Some(fw) = pick(&merged, &["firmwareVersion", "fwVersion", "version"]) {
        lines.push(format!("Прошивка: {}", fmt_value(fw)));
    }
    if let Some(tz) = pick(&merged, &["timeZoneId", "timeZone", "timezone"]) {
        lines.push(format!("Часовой пояс: {}", fmt_value(tz)));
    }

    let trait_by_path: HashMap<&str, &Value> = traits
        .iter()
        .filter_map(|t| Some((t.get("path")?.as_str()?, t)))
        .collect();
    for (path, label) in TRAIT_LABELS {
        let Some(trait_) = trait_by_path.get(path) else { continue };
        let Some(value) = trait_.get("value").filter(|v| !v.is_null() && v.as_str() != Some(""))
        else {
            continue;
        };
        let mut unit = trait_
            .get("unit")
            .and_then(|u| u.as_str())
            .unwrap_or("")
            .to_string();
        if *path == "1.171.20119" && unit.is_empty() {
            unit = " dBm".into();
        } else if !unit.is_empty() && !unit.starts_with(' ') {
            unit = format!(" {unit}");
        }
        if *path == "1.147.32969" {
            lines.push(format!("{label}: {}", fmt_switch(value)));
        } else {
            lines.push(format!("{label}: {}{}", fmt_value(value), unit));
        }
    }

    let mut setting_lines = Vec::new();
    for (rid, label) in SETTING_LABELS {
        if let Some(value) = settings.get(*rid) {
            if rid.starts_with("14.") {
                setting_lines.push(format!("{label}: {}", fmt_value(value)));
            } else {
                setting_lines.push(format!("{label}: {}", fmt_switch(value)));
            }
        }
    }
    if !setting_lines.is_empty() {
        lines.push(String::new());
        lines.push("Настройки камеры (только чтение):".into());
        lines.extend(setting_lines.into_iter().map(|l| format!("  {l}")));
    }

    let mut event_lines = Vec::new();
    for (rid, _label) in EVENT_RIDS {
        if let Some(value) = events.get(*rid).filter(|v| !v.is_null() && v.as_str() != Some("")) {
            event_lines.push(format!(
                "{} [{rid}]: {}",
                event_notification_text(rid, value),
                fmt_value(value)
            ));
        }
    }
    if let Some(btn) = trait_by_path.get("2.170.32928") {
        if let Some(time) = btn.get("traitTime").filter(|v| !v.is_null()) {
            let value = btn.get("value").cloned().unwrap_or(Value::Null);
            event_lines.insert(
                0,
                format!(
                    "Кнопка звонка: {} (время trait: {})",
                    fmt_value(&value),
                    fmt_value(time)
                ),
            );
        }
    }
    (lines, event_lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn face_name_from_json_string_value() {
        let v = json!(r#"{"faceName":"Анастасия","eventType":"face"}"#);
        assert_eq!(event_notification_text("13.95.85", &v), "Распознано лицо: Анастасия");
    }

    #[test]
    fn face_name_from_nested_object() {
        let v = json!({"data": {"person": {"nickName": "Анастасия"}}});
        assert_eq!(event_notification_text("13.11.85", &v), "Обнаружено лицо: Анастасия");
    }

    #[test]
    fn motion_and_stranger_kinds() {
        assert_eq!(
            event_notification_text("13.95.85", &json!("motion_detected")),
            "Обнаружено движение"
        );
        assert_eq!(
            event_notification_text("13.95.85", &json!({"type": "stranger_face"})),
            "Незнакомое лицо у двери"
        );
    }

    #[test]
    fn scalar_value_falls_back_to_rid_text() {
        assert_eq!(event_notification_text("13.9.85", &json!(1734020460)), "Обнаружено движение");
        assert_eq!(event_notification_text("13.95.85", &json!(1)), "Распознано лицо");
        assert_eq!(event_notification_text("button_time", &json!(1)), "Кто-то у двери");
    }

    #[test]
    fn event_flags_doorbell_and_motion() {
        assert_eq!(event_flags("button_time", "Кто-то у двери"), (true, true));
        assert_eq!(event_flags("13.9.85", "Обнаружено движение"), (false, true));
        assert_eq!(event_flags("13.95.85", "Распознано лицо: Анастасия"), (false, true));
        assert_eq!(event_flags("13.12.85", "Тревога: демонтаж устройства"), (false, false));
    }

    #[test]
    fn ids_and_urls_are_not_names() {
        let v = json!({"faceId": "a1b2c3d4e5f6", "faceImageUrl": "https://example.com/x.jpg"});
        assert_eq!(event_notification_text("13.95.85", &v), "Распознано лицо");
    }
}
