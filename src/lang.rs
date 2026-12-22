//! The app's language: English or Brazilian Portuguese.
//!
//! Each text is written in both, side by side: `tr!("Save", "Salvar")`, or
//! `trf!` for one with values in it, where the compiler checks both. The
//! window sets the language when it opens (`init`). Commands in a terminal and
//! the server never do, so they stay in English.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

static PORTUGUESE: AtomicBool = AtomicBool::new(false);

/// `Config::language`'s values; none follows the system.
pub const ENGLISH: &str = "en";
pub const BRAZILIAN: &str = "pt-BR";

/// Whether texts show in Portuguese.
pub fn pt() -> bool {
    PORTUGUESE.load(Relaxed)
}

/// Uses the language chosen in Settings, or the system's.
#[cfg(feature = "client")]
pub fn init(chosen: Option<&str>) {
    let pt = match chosen {
        Some(BRAZILIAN) => true,
        Some(ENGLISH) => false,
        _ => system_is_portuguese(),
    };
    PORTUGUESE.store(pt, Relaxed);
}

#[cfg(all(feature = "client", windows))]
fn system_is_portuguese() -> bool {
    const LANG_PORTUGUESE: u16 = 0x16;
    // The low 10 bits are the language, the rest its country.
    let id = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
    id & 0x3ff == LANG_PORTUGUESE
}

#[cfg(all(feature = "client", not(windows)))]
fn system_is_portuguese() -> bool {
    // The first one set wins, as for every other program.
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .find(|v| !v.is_empty())
        .is_some_and(|v| is_portuguese(&v))
}

/// Whether a locale name (`pt_BR.UTF-8`, `pt-BR`, `pt`) is Portuguese.
#[cfg_attr(windows, allow(dead_code))]
fn is_portuguese(locale: &str) -> bool {
    locale.split(['_', '-', '.', '@']).next().is_some_and(|l| l.eq_ignore_ascii_case("pt"))
}

/// A text in the app's language: English, then Portuguese.
macro_rules! tr {
    ($en:literal, $pt:literal $(,)?) => {
        if $crate::lang::pt() { $pt } else { $en }
    };
}

/// `format!` in the app's language: English, then Portuguese, then the values.
macro_rules! trf {
    ($en:literal, $pt:literal $(, $arg:expr)* $(,)?) => {
        if $crate::lang::pt() { format!($pt $(, $arg)*) } else { format!($en $(, $arg)*) }
    };
}

/// Why a server refused us. Servers only speak English (see `Relay::handle`);
/// a reason this version doesn't know is shown as it came.
#[cfg(feature = "client")]
pub fn refusal(msg: String) -> String {
    if pt() { refusal_pt(&msg).unwrap_or(msg) } else { msg }
}

#[cfg_attr(not(feature = "client"), allow(dead_code))]
fn refusal_pt(msg: &str) -> Option<String> {
    if msg == "wrong server password" {
        return Some("senha do servidor incorreta".into());
    }
    if msg == "invalid nick" {
        return Some("nome inválido".into());
    }
    if msg.starts_with("version mismatch") {
        return Some("o app e o servidor são de versões incompatíveis; atualize o shoulder".into());
    }
    if let Some(nick) = msg.strip_prefix("someone else is already live as ") {
        return Some(format!("outra pessoa já está ao vivo como {nick}"));
    }
    let nick = msg.strip_prefix("nobody called ")?.strip_suffix(" is hosting here")?;
    Some(format!("ninguém chamado {nick} está transmitindo aqui"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portuguese_locales() {
        for l in ["pt_BR.UTF-8", "pt-BR", "pt", "pt_PT@euro"] {
            assert!(is_portuguese(l), "{l}");
        }
        for l in ["en_US.UTF-8", "C", "", "ptx_XX"] {
            assert!(!is_portuguese(l), "{l}");
        }
    }

    #[test]
    fn refusals_in_portuguese() {
        assert_eq!(refusal_pt("someone else is already live as ana").unwrap(), "outra pessoa já está ao vivo como ana");
        assert_eq!(refusal_pt("nobody called ana is hosting here").unwrap(), "ninguém chamado ana está transmitindo aqui");
        assert_eq!(refusal_pt("something newer"), None);
    }
}
