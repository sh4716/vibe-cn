//! Zero-dependency Traditional-to-Simplified Chinese (`t2s`) converter backed by the official
//! Apache-2.0 OpenCC `TSCharacters` and `TSPhrases` dictionaries, plus Whisper prompt helpers.

use std::collections::HashMap;
use std::sync::OnceLock;

pub const FORCE_SIMPLIFIED_CHINESE_KEY: &str = "transcription.forceSimplifiedChinese";
pub const SIMPLIFIED_CHINESE_PROMPT: &str = "以下是简体中文的句子。";

const TS_CHARACTERS: &str = include_str!("zh_data/TSCharacters.txt");
const TS_PHRASES: &str = include_str!("zh_data/TSPhrases.txt");

struct Converter {
    phrases: HashMap<&'static str, &'static str>,
    chars: HashMap<char, &'static str>,
    max_phrase_chars: usize,
}

impl Converter {
    fn load() -> Self {
        let mut phrases = HashMap::new();
        let mut chars = HashMap::new();
        let mut max_phrase_chars = 1usize;

        for (key, value) in parse_dict(TS_PHRASES) {
            let char_len = key.chars().count();
            if char_len >= 2 {
                phrases.insert(key, value);
                if char_len > max_phrase_chars {
                    max_phrase_chars = char_len;
                }
            }
        }
        for (key, value) in parse_dict(TS_CHARACTERS) {
            let mut iter = key.chars();
            if let (Some(ch), None) = (iter.next(), iter.next()) {
                chars.insert(ch, value);
            }
        }

        Self {
            phrases,
            chars,
            max_phrase_chars,
        }
    }

    fn convert(&self, input: &str) -> String {
        if input.is_ascii() {
            return input.to_string();
        }
        let char_indices: Vec<(usize, char)> = input.char_indices().collect();
        let total = char_indices.len();
        let mut out = String::with_capacity(input.len());
        let mut i = 0;

        while i < total {
            let start_byte = char_indices[i].0;
            let mut matched = false;

            let max_len = self.max_phrase_chars.min(total - i);
            for len in (2..=max_len).rev() {
                let end_byte = if i + len < total {
                    char_indices[i + len].0
                } else {
                    input.len()
                };
                if let Some(replacement) = self.phrases.get(&input[start_byte..end_byte]) {
                    out.push_str(replacement);
                    i += len;
                    matched = true;
                    break;
                }
            }

            if !matched {
                let ch = char_indices[i].1;
                if let Some(replacement) = self.chars.get(&ch) {
                    out.push_str(replacement);
                } else {
                    out.push(ch);
                }
                i += 1;
            }
        }
        out
    }
}

fn parse_dict(content: &'static str) -> impl Iterator<Item = (&'static str, &'static str)> {
    content.lines().filter_map(|line| {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return None;
        }
        let (key, rest) = trimmed.split_once('\t')?;
        let first_candidate = rest.split_whitespace().next()?;
        if key.is_empty() || first_candidate.is_empty() {
            return None;
        }
        Some((key, first_candidate))
    })
}

fn converter() -> &'static Converter {
    static INSTANCE: OnceLock<Converter> = OnceLock::new();
    INSTANCE.get_or_init(Converter::load)
}

/// Convert Traditional Chinese characters and phrases to Simplified Chinese.
pub fn to_simplified(input: &str) -> String {
    converter().convert(input)
}

/// Whether `lang` explicitly requests Chinese transcription.
pub fn is_chinese_lang(lang: Option<&str>) -> bool {
    let Some(raw) = lang.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let lower = raw.to_ascii_lowercase();
    lower == "zh" || lower == "chinese" || lower.starts_with("zh-") || lower.starts_with("zh_")
}

/// True when `text` contains Japanese Hiragana or Katakana.
pub fn contains_japanese_kana(text: &str) -> bool {
    text.chars()
        .any(|ch| matches!(ch, '\u{3040}'..='\u{309F}' | '\u{30A0}'..='\u{30FF}'))
}

/// Whether a streamed segment should pass through Traditional-to-Simplified conversion.
/// Runs for explicit Chinese language, or `auto`/unset when the text is not Japanese.
pub fn should_convert_segment(lang: Option<&str>, text: &str) -> bool {
    if is_chinese_lang(lang) {
        return true;
    }
    let is_auto = lang
        .map(str::trim)
        .is_none_or(|value| value.is_empty() || value.eq_ignore_ascii_case("auto"));
    is_auto && !contains_japanese_kana(text)
}

/// Layer 1: inject a Simplified Chinese initial prompt for Chinese transcription when the user
/// has not supplied a custom prompt and translation-to-English is off.
pub fn apply_simplified_prompt(lang: Option<&str>, translate: bool, init_prompt: Option<&str>) -> Option<String> {
    if translate {
        return init_prompt.map(str::to_string);
    }
    if init_prompt.is_some_and(|prompt| !prompt.trim().is_empty()) {
        return init_prompt.map(str::to_string);
    }
    if is_chinese_lang(lang) {
        Some(SIMPLIFIED_CHINESE_PROMPT.to_string())
    } else {
        init_prompt.map(str::to_string)
    }
}

/// Read the persisted `transcription.forceSimplifiedChinese` toggle (defaults to `true`).
pub fn is_enabled_in_store(app_handle: &tauri::AppHandle) -> bool {
    crate::cmd::config::get_store(app_handle)
        .ok()
        .and_then(|store| store.get(FORCE_SIMPLIFIED_CHINESE_KEY))
        .and_then(|value| value.as_bool())
        .unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_traditional_text_and_respects_phrase_disambiguation() {
        assert_eq!(
            to_simplified("繁體中文轉簡體中文，我們在這裡開會。"),
            "繁体中文转简体中文，我们在这里开会。"
        );
        assert_eq!(to_simplified("一目瞭然與臺灣音樂"), "一目了然与台湾音乐");
        // Context-sensitive characters preserved by OpenCC TSPhrases:
        assert_eq!(to_simplified("乾隆皇帝的著作非常著名"), "乾隆皇帝的著作非常著名");
        assert_eq!(to_simplified("房間很乾淨，天氣乾燥"), "房间很干净，天气干燥");
        // Pure English passes through untouched.
        assert_eq!(to_simplified("Hello, Whisper Large v3 Turbo!"), "Hello, Whisper Large v3 Turbo!");
    }

    #[test]
    fn protects_japanese_kanji_under_auto_or_ja() {
        let ja = "今日は東京の會議室で発表します";
        assert!(!should_convert_segment(Some("ja"), ja));
        assert!(!should_convert_segment(Some("auto"), ja));
        assert!(!should_convert_segment(None, ja));

        let zh = "今天我們在會議室裡開會";
        assert!(should_convert_segment(Some("zh"), zh));
        assert!(should_convert_segment(Some("auto"), zh));
        assert!(should_convert_segment(None, zh));
        assert!(!should_convert_segment(Some("en"), zh));
    }

    #[test]
    fn injects_prompt_only_for_chinese_when_custom_prompt_is_empty() {
        assert_eq!(
            apply_simplified_prompt(Some("zh"), false, None).as_deref(),
            Some(SIMPLIFIED_CHINESE_PROMPT)
        );
        assert_eq!(
            apply_simplified_prompt(Some("zh-CN"), false, Some("   ")).as_deref(),
            Some(SIMPLIFIED_CHINESE_PROMPT)
        );
        assert_eq!(
            apply_simplified_prompt(Some("zh"), false, Some("专业医学术语")).as_deref(),
            Some("专业医学术语")
        );
        assert_eq!(apply_simplified_prompt(Some("zh"), true, None), None);
        assert_eq!(apply_simplified_prompt(Some("en"), false, None), None);
        assert_eq!(apply_simplified_prompt(Some("auto"), false, None), None);
    }
}
