//! Translations through gettext (the system's libintl, glibc on Linux). Every text the app shows
//! goes through `gettext`, `ngettext`, `pgettext` or the `tr!`/`trn!` macros, which
//! `po/update-pot.sh` extracts into `po/conflux.pot`. With no translation installed, gettext
//! returns the English text as written.
//!
//! Placeholders are named (`{name}`) and filled in after translation, so a translation may put
//! them in any order.

use std::fmt::Display;
use std::path::PathBuf;

pub use gettextrs::{ngettext, pgettext};

/// The gettext domain: `<prefix>/share/locale/<lang>/LC_MESSAGES/conflux.mo`.
const DOMAIN: &str = crate::PROJECT;

/// Picks the user's locale and binds the translations of the installation the binary runs from.
/// Call it first in `main`, before any other thread starts.
pub fn init() {
    // SAFETY: `main` calls this before it starts a thread (the call probe, GTK, tokio), so nothing
    // reads the locale or the environment while it changes.
    unsafe {
        gettextrs::setlocale(gettextrs::LocaleCategory::LcAll, "");
    }
    // A binary outside a `bin` folder (`cargo run`) keeps libintl's default folder: it is not
    // installed, and its texts stay English unless that folder has Conflux's translations.
    if let Some(dir) = locale_dir()
        && let Err(error) = gettextrs::bindtextdomain(DOMAIN, dir)
    {
        log::warn!("Could not bind the translations: {error}");
    }
    if let Err(error) = gettextrs::bind_textdomain_codeset(DOMAIN, "UTF-8") {
        log::warn!("Could not set the translations' encoding: {error}");
    }
    if let Err(error) = gettextrs::textdomain(DOMAIN) {
        log::warn!("Could not choose the translations: {error}");
    }
}

/// `<prefix>/share/locale` for a binary installed as `<prefix>/bin/conflux` (install.sh).
fn locale_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let bin = exe.parent()?;
    if bin.file_name()? != "bin" {
        return None;
    }
    Some(bin.parent()?.join("share").join("locale"))
}

/// The translation of `text`. An empty text stays empty: gettext would return the catalog's
/// header for it, and texts marked with `gettext_noop` (a status without words) can be empty.
pub fn gettext<T: Into<String>>(text: T) -> String {
    let text = text.into();
    if text.is_empty() {
        return text;
    }
    gettextrs::gettext(text)
}

/// Marks a text in a `const` for extraction; translate it with `gettext` where it is shown.
pub const fn gettext_noop(text: &'static str) -> &'static str {
    text
}

/// A count for `ngettext`: counts beyond `u32` take the last plural form.
pub fn count<N: TryInto<u32>>(n: N) -> u32 {
    n.try_into().unwrap_or(u32::MAX)
}

/// Fills the `{name}` placeholders of a translated text in one pass: a value that itself holds
/// `{name}` stays as it is. A placeholder without a value stays as written.
pub fn fill(text: &str, args: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let value = after.find('}').and_then(|end| {
            let name = &after[..end];
            args.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (end, value))
        });
        match value {
            Some((end, value)) => {
                out.push_str(&value.to_string());
                rest = &after[end + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `tr!("Call with {name}", name = who)`: the translation of the text with its placeholders
/// filled in.
macro_rules! tr {
    ($text:literal $(, $name:ident = $value:expr)* $(,)?) => {
        $crate::i18n::fill(
            &$crate::i18n::gettext($text),
            &[$((stringify!($name), &$value as &dyn ::std::fmt::Display)),*],
        )
    };
}

/// `trn!("{n} reply", "{n} replies", count, n = count)`: the plural form for `count`, with its
/// placeholders filled in.
macro_rules! trn {
    ($one:literal, $many:literal, $n:expr $(, $name:ident = $value:expr)* $(,)?) => {
        $crate::i18n::fill(
            &$crate::i18n::ngettext($one, $many, $crate::i18n::count($n)),
            &[$((stringify!($name), &$value as &dyn ::std::fmt::Display)),*],
        )
    };
}

pub(crate) use {tr, trn};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_named_placeholders_in_any_order() {
        assert_eq!(
            fill("{b} then {a}", &[("a", &1), ("b", &"two")]),
            "two then 1"
        );
    }

    #[test]
    fn values_are_not_filled_again() {
        assert_eq!(fill("{a}, {b}", &[("a", &"{b}"), ("b", &2)]), "{b}, 2");
    }

    #[test]
    fn unknown_placeholders_and_braces_stay() {
        assert_eq!(fill("{x} {a} {", &[("a", &1)]), "{x} 1 {");
    }

    #[test]
    fn an_empty_text_stays_empty() {
        assert_eq!(gettext(""), "");
    }

    #[test]
    fn untranslated_texts_are_the_english_ones() {
        assert_eq!(tr!("Call with {name}", name = "Ada"), "Call with Ada");
        assert_eq!(trn!("{n} reply", "{n} replies", 1usize, n = 1), "1 reply");
        assert_eq!(trn!("{n} reply", "{n} replies", 3usize, n = 3), "3 replies");
        assert_eq!(pgettext("verb", "Open"), "Open");
    }
}
