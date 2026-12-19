//! Words and date formats for the keypad's screen.
//!
//! To add a language: add a variant to [`Language`], its setting name to [`LANGUAGES`], a
//! column to every row of [`STRINGS`], and its day and month names to [`NAMES`]. The tests
//! check that no row is left without a translation.

use chrono::{Datelike, NaiveDate};

/// Language setting values, as stored in `splash_config.json` and shown in Settings.
pub const LANGUAGES: &[&str] = &["system", "english", "polish"];
/// Date format setting values. "system" follows the Windows short date format; the others are
/// patterns that use the same tokens Windows does (d, dd, M, MM, yy, yyyy).
pub const DATE_FORMATS: &[&str] = &[
    "system",
    "dd.MM.yyyy",
    "dd/MM/yyyy",
    "MM/dd/yyyy",
    "yyyy-MM-dd",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    English = 0,
    Polish = 1,
}

/// Screen text by key: one column per [`Language`], in the order of its variants.
const STRINGS: &[(&str, [&str; 2])] = &[
    ("muted", ["MUTED", "WYCISZONY"]),
    ("mic_off", ["MIC OFF", "MIKROFON WYL."]),
    ("deafened", ["DEAFENED", "OGLUSZONY"]),
    ("mic_sound_off", ["MIC + SOUND OFF", "MIKR.+DZWIEK WYL"]),
    ("unmuted", ["UNMUTED", "WLACZONY"]),
    ("mic_on", ["MIC ON", "MIKROFON WL."]),
    ("on", ["ON", "WL."]),
    ("off", ["OFF", "WYL."]),
    ("auto_gain", ["AUTO GAIN", "AUTO WZMOCNIENIE"]),
    ("echo_cancel", ["ECHO CANCEL", "REDUKCJA ECHA"]),
    ("noise_suppress", ["NOISE SUPPRESS", "TLUMIENIE SZUMU"]),
    ("qos_priority", ["QOS PRIORITY", "PRIORYTET QOS"]),
    ("silence_warning", ["SILENCE WARNING", "OSTRZ. O CISZY"]),
    ("input_mode", ["INPUT MODE", "TRYB WEJSCIA"]),
    ("push_to_talk", ["PUSH TO TALK", "NACISNIJ I MOW"]),
    ("voice_activity", ["VOICE ACTIVITY", "AKTYWNOSC GLOSU"]),
    ("mic_volume", ["MIC VOLUME", "GLOSNOSC MIKR."]),
    ("output_volume", ["OUTPUT VOLUME", "GLOSNOSC WYJ."]),
    ("not_signed_in", ["NOT SIGNED IN", "NIEZALOGOWANY"]),
    ("volume", ["VOLUME", "GLOSNOSC"]),
    ("unavailable", ["UNAVAILABLE", "NIEDOSTEPNE"]),
    ("media", ["MEDIA", "MEDIA"]),
    ("no_media", ["No media", "Brak multimediow"]),
    ("no_title", ["No title", "Brak tytulu"]),
    ("closed", ["CLOSED", "ZAMKN."]),
    ("open", ["OPEN", "OTWARTE"]),
    ("loading", ["LOAD", "LADOW."]),
    ("stop", ["STOP", "STOP"]),
    ("play", ["PLAY", "GRA"]),
    ("pause", ["PAUSE", "PAUZA"]),
];

/// Day names from Monday, full then short, and short month names, per [`Language`].
struct Names {
    weekdays: [&'static str; 7],
    weekdays_short: [&'static str; 7],
    months_short: [&'static str; 12],
}

const NAMES: [Names; 2] = [
    Names {
        weekdays: [
            "Monday",
            "Tuesday",
            "Wednesday",
            "Thursday",
            "Friday",
            "Saturday",
            "Sunday",
        ],
        weekdays_short: ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"],
        months_short: [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ],
    },
    Names {
        weekdays: [
            "Poniedziałek",
            "Wtorek",
            "Środa",
            "Czwartek",
            "Piątek",
            "Sobota",
            "Niedziela",
        ],
        weekdays_short: ["Pon", "Wt", "Śr", "Czw", "Pt", "Sob", "Nd"],
        months_short: [
            "Sty", "Lut", "Mar", "Kwi", "Maj", "Cze", "Lip", "Sie", "Wrz", "Paź", "Lis", "Gru",
        ],
    },
];

/// The resolved language and date pattern the screen uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Locale {
    pub language: Language,
    /// A Windows-style short date pattern, such as dd.MM.yyyy.
    pub date_pattern: String,
}

impl Default for Locale {
    fn default() -> Self {
        Self {
            language: Language::English,
            date_pattern: "dd.MM.yyyy".into(),
        }
    }
}

impl Language {
    /// The language's own name, for settings.
    pub fn name(self) -> &'static str {
        match self {
            Language::English => "English",
            Language::Polish => "Polski",
        }
    }
}

impl Locale {
    /// Resolves the two settings, asking Windows for any that are set to "system".
    pub fn from_settings(language: &str, date_format: &str) -> Self {
        let language = match language {
            "english" => Language::English,
            "polish" => Language::Polish,
            _ => system_language(),
        };
        let date_pattern = if date_format == "system" || !DATE_FORMATS.contains(&date_format) {
            system_date_pattern().unwrap_or_else(|| Locale::default().date_pattern)
        } else {
            date_format.to_owned()
        };
        Self {
            language,
            date_pattern,
        }
    }

    pub fn text(&self, key: &str) -> &'static str {
        STRINGS
            .iter()
            .find(|(name, _)| *name == key)
            .map_or("?", |(_, columns)| columns[self.language as usize])
    }

    fn names(&self) -> &'static Names {
        &NAMES[self.language as usize]
    }

    pub fn weekday(&self, date: NaiveDate) -> &'static str {
        self.names().weekdays[date.weekday().num_days_from_monday() as usize]
    }

    pub fn weekday_short(&self, date: NaiveDate) -> &'static str {
        self.names().weekdays_short[date.weekday().num_days_from_monday() as usize]
    }

    pub fn month_short(&self, date: NaiveDate) -> &'static str {
        self.names().months_short[date.month0() as usize]
    }

    /// The date in the full pattern, such as 19.12.2026.
    pub fn date(&self, date: NaiveDate) -> String {
        format_pattern(&self.date_pattern, date)
    }

    /// The date without its year, such as 19.12.
    pub fn date_short(&self, date: NaiveDate) -> String {
        format_pattern(&without_year(&self.date_pattern), date)
    }
}

/// Formats a Windows-style date pattern. Tokens: d, dd, M, MM, yy, yyyy; quoted text and
/// other characters are copied. Longer tokens (ddd, MMM) are written as numbers too, since
/// day and month names have their own placeholders.
fn format_pattern(pattern: &str, date: NaiveDate) -> String {
    let mut output = String::new();
    let chars: Vec<char> = pattern.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let current = chars[index];
        let run = chars[index..].iter().take_while(|&&c| c == current).count();
        match current {
            'd' if run == 1 => output += &date.day().to_string(),
            'd' => output += &format!("{:02}", date.day()),
            'M' if run == 1 => output += &date.month().to_string(),
            'M' => output += &format!("{:02}", date.month()),
            'y' if run <= 2 => output += &format!("{:02}", date.year() % 100),
            'y' => output += &format!("{:04}", date.year()),
            '\'' => {
                let end = chars[index + 1..]
                    .iter()
                    .position(|&c| c == '\'')
                    .map_or(chars.len(), |offset| index + 1 + offset);
                output.extend(&chars[index + 1..end]);
                index = end + 1;
                continue;
            }
            _ => output.extend(std::iter::repeat_n(current, run)),
        }
        index += run;
    }
    output
}

/// Drops the year and the separator next to it: dd.MM.yyyy → dd.MM, yyyy-MM-dd → MM-dd.
fn without_year(pattern: &str) -> String {
    let Some(start) = pattern.find('y') else {
        return pattern.to_owned();
    };
    let end = start + pattern[start..].chars().take_while(|&c| c == 'y').count();
    let (before, after) = (&pattern[..start], &pattern[end..]);
    let is_field = |c: char| c.is_ascii_alphabetic();
    if after.chars().next().is_some_and(|c| !is_field(c)) && before.is_empty() {
        after.trim_start_matches(|c: char| !is_field(c)).to_owned()
    } else {
        format!(
            "{}{}",
            before.trim_end_matches(|c: char| !is_field(c)),
            after
        )
    }
}

#[cfg(windows)]
fn system_language() -> Language {
    // Primary language of the Windows display language; 0x15 is Polish.
    let language = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
    if language & 0x3ff == 0x15 {
        Language::Polish
    } else {
        Language::English
    }
}

#[cfg(not(windows))]
fn system_language() -> Language {
    let lang = std::env::var("LANG").unwrap_or_default();
    if lang.starts_with("pl") {
        Language::Polish
    } else {
        Language::English
    }
}

#[cfg(windows)]
fn system_date_pattern() -> Option<String> {
    use windows::Win32::Globalization::{GetLocaleInfoEx, LOCALE_SSHORTDATE};
    let mut buffer = [0u16; 80];
    let length = unsafe {
        GetLocaleInfoEx(
            windows::core::PCWSTR::null(),
            LOCALE_SSHORTDATE,
            Some(&mut buffer),
        )
    };
    let length = usize::try_from(length).ok()?.checked_sub(1)?;
    let pattern = String::from_utf16(&buffer[..length]).ok()?;
    (!pattern.trim().is_empty()).then_some(pattern)
}

#[cfg(not(windows))]
fn system_date_pattern() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_string_has_every_language_and_unknown_keys_are_visible() {
        for (key, columns) in STRINGS {
            // The keypad shows at most 16 characters a line.
            assert!(
                columns
                    .iter()
                    .all(|text| !text.is_empty() && text.chars().count() <= 16),
                "{key}"
            );
        }
        let polish = Locale {
            language: Language::Polish,
            ..Locale::default()
        };
        assert_eq!(polish.text("muted"), "WYCISZONY");
        assert_eq!(polish.text("no-such-key"), "?");
    }

    #[test]
    fn dates_follow_the_pattern_and_language() {
        let date = NaiveDate::from_ymd_opt(2026, 12, 19).unwrap();
        let locale = |language, pattern: &str| Locale {
            language,
            date_pattern: pattern.into(),
        };
        let polish = locale(Language::Polish, "dd.MM.yyyy");
        assert_eq!(polish.date(date), "19.12.2026");
        assert_eq!(polish.date_short(date), "19.12");
        assert_eq!(polish.weekday(date), "Sobota");
        assert_eq!(polish.weekday_short(date), "Sob");
        assert_eq!(polish.month_short(date), "Gru");
        let iso = locale(Language::English, "yyyy-MM-dd");
        assert_eq!(iso.date(date), "2026-12-19");
        assert_eq!(iso.date_short(date), "12-19");
        assert_eq!(iso.weekday_short(date), "Sat");
        let us = locale(Language::English, "M/d/yy");
        assert_eq!(us.date(date), "12/19/26");
        assert_eq!(us.date_short(date), "12/19");
        assert_eq!(
            locale(Language::English, "d 'of' MM").date(date),
            "19 of 12"
        );
    }

    #[test]
    fn explicit_settings_skip_windows() {
        let locale = Locale::from_settings("polish", "yyyy-MM-dd");
        assert_eq!(locale.language, Language::Polish);
        assert_eq!(locale.date_pattern, "yyyy-MM-dd");
    }
}
