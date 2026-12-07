//! Embedded Fluent catalogs for application text. Terminal output, filenames and
//! user input are values, never translation identifiers.

mod catalog;
mod language;
mod message;

use catalog::Catalog;
use fluent_bundle::FluentArgs;
use std::sync::OnceLock;

pub use language::{Language, current_language, set_language};
pub use message::{Argument, Message};

struct LocaleDefinition {
    code: &'static str,
    native_name: &'static str,
    plain: &'static [Option<&'static str>],
    runtime: &'static str,
    #[cfg(test)]
    sources: &'static [&'static str],
    catalog: OnceLock<Catalog>,
}

include!(concat!(env!("OUT_DIR"), "/i18n_catalogs.rs"));

impl LocaleDefinition {
    fn catalog(&self) -> &Catalog {
        self.catalog
            .get_or_init(|| Catalog::new(self.code, [self.runtime.to_owned()]))
    }
}

/// Translate an identifier without arguments. Untranslated messages use the
/// English catalog; unknown dynamic text is returned unchanged.
pub fn tr(id: &str) -> &str {
    text_in(current_language(), id)
}

fn text_in(language: Language, id: &str) -> &str {
    static_text(language, id).unwrap_or(id)
}

fn static_text(language: Language, id: &str) -> Option<&'static str> {
    let index = STATIC_MESSAGES.binary_search(&id).ok()?;
    LOCALES[language.locale_index()].plain[index]
        .or_else(|| LOCALES[Language::English.locale_index()].plain[index])
}

/// Format a message with typed Fluent arguments. Numeric arguments retain their
/// numeric type for locale-specific plural selection.
pub fn format(id: &str, arguments: &[(&str, Argument)]) -> String {
    format_in(current_language(), id, arguments)
}

fn format_in(language: Language, id: &str, arguments: &[(&str, Argument)]) -> String {
    if let Some(text) = static_text(language, id) {
        return text.to_owned();
    }
    if DYNAMIC_MESSAGES.binary_search(&id).is_err() {
        return id.to_owned();
    }
    let mut values = FluentArgs::with_capacity(arguments.len());
    for (name, argument) in arguments {
        values.set(*name, argument.value_in(language));
    }
    LOCALES[language.locale_index()]
        .catalog()
        .format(id, Some(&values))
        .or_else(|| {
            LOCALES[Language::English.locale_index()]
                .catalog()
                .format(id, Some(&values))
        })
        .unwrap_or_else(|| id.to_owned())
}

/// Format a message immediately. Use [`msg!`](crate::msg) for text retained in
/// application state so changing the language can update it later.
#[macro_export]
macro_rules! trf {
    ($id:expr $(, $name:ident = $value:expr)* $(,)?) => {
        $crate::i18n::format(
            $id,
            &[$((stringify!($name), $crate::i18n::Argument::from(&$value))),*],
        )
    };
}

/// Retain a translation identifier and typed arguments until the text is shown.
#[macro_export]
macro_rules! msg {
    ($id:expr $(, $name:ident = $value:expr)* $(,)?) => {
        $crate::i18n::Message::with_args(
            $id,
            vec![$((stringify!($name), $crate::i18n::Argument::from(&$value))),*],
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiled_translations_match_the_complete_fluent_resources() {
        for language in Language::available().skip(1) {
            let locale = &LOCALES[language.locale_index()];
            let original =
                Catalog::new(locale.code, locale.sources.iter().map(|s| (*s).to_owned()));
            for id in STATIC_MESSAGES {
                assert_eq!(
                    static_text(language, id),
                    original.format(id, None).as_deref(),
                    "{} {id}",
                    locale.code
                );
            }
            for count in [0, 1, 2] {
                let mut args = FluentArgs::new();
                for name in TEST_ARGUMENTS {
                    args.set(*name, count);
                }
                for id in DYNAMIC_MESSAGES {
                    let expected = original.format(id, Some(&args));
                    assert!(expected.is_some(), "{} {id}", locale.code);
                    assert_eq!(
                        locale.catalog().format(id, Some(&args)),
                        expected,
                        "{} {id}",
                        locale.code
                    );
                }
            }
        }
    }

    #[test]
    fn invalid_message_arguments_fall_back_without_panicking() {
        let catalog = Catalog::new("en", ["message = { $required }".into()]);
        assert!(catalog.format("message", None).is_none());
        assert_eq!(
            format_in(Language::English, messages::COMMON_TIME_MINUTES_AGO, &[]),
            messages::COMMON_TIME_MINUTES_AGO
        );
    }

    #[test]
    fn fluent_uses_locale_plural_rules_and_literal_parameter_values() {
        let source = "count = { $count ->\n    [one] one\n    [few] few\n   *[other] other\n}\npath = { $path }";
        let english = Catalog::new("en", [source.into()]);
        let russian = Catalog::new("ru", [source.into()]);
        for (catalog, count, expected) in [
            (&english, 1, "one"),
            (&english, 2, "other"),
            (&russian, 1, "one"),
            (&russian, 2, "few"),
            (&russian, 5, "other"),
        ] {
            let mut arguments = FluentArgs::new();
            arguments.set("count", count);
            assert_eq!(catalog.format("count", Some(&arguments)).unwrap(), expected);
        }
        let mut arguments = FluentArgs::new();
        arguments.set("path", "/tmp/{ $count }/file");
        assert_eq!(
            english.format("path", Some(&arguments)).unwrap(),
            "/tmp/{ $count }/file"
        );
    }

    #[test]
    fn static_messages_resolve_terms() {
        let catalog = Catalog::new(
            "en",
            ["-app = RustTerm\nwelcome = Welcome to { -app }".into()],
        );
        assert_eq!(
            catalog.format("welcome", None).as_deref(),
            Some("Welcome to RustTerm")
        );
        assert!(catalog.format("unknown", None).is_none());
        assert_eq!(text_in(Language::English, "unknown"), "unknown");
    }

    #[test]
    fn number_function_is_available_in_cached_and_parameterized_messages() {
        let source = "fixed = { NUMBER(1) }\nrank = { NUMBER($count, type: \"ordinal\") ->\n    [two] { $count }nd\n   *[other] { $count }th\n}";
        let catalog = Catalog::new("en", [source.into()]);
        assert_eq!(catalog.format("fixed", None).as_deref(), Some("1"));
        for (count, expected) in [(12, "12th"), (22, "22nd")] {
            let mut arguments = FluentArgs::new();
            arguments.set("count", count);
            assert_eq!(catalog.format("rank", Some(&arguments)).unwrap(), expected);
        }
    }

    #[test]
    fn embedded_catalogs_select_count_forms() {
        for (language, count, expected) in [
            (Language::English, 1, "1 minute ago"),
            (Language::English, 2, "2 minutes ago"),
            (Language::SimplifiedChinese, 1, "1 分钟前"),
        ] {
            assert_eq!(
                format_in(
                    language,
                    messages::COMMON_TIME_MINUTES_AGO,
                    &[("count", count.into())],
                ),
                expected
            );
        }
    }

    #[test]
    fn embedded_catalogs_preserve_significant_whitespace() {
        for (language, count, expected) in [
            (Language::English, 1, "\nand 1 more item"),
            (Language::English, 2, "\nand 2 more items"),
            (Language::SimplifiedChinese, 1, "\n以及另外 1 项"),
        ] {
            assert_eq!(
                format_in(
                    language,
                    messages::SFTP_ADDITIONAL_ITEM_COUNT,
                    &[("count", count.into())],
                ),
                expected
            );
        }
        assert_eq!(
            text_in(
                Language::English,
                messages::TERMINAL_STATUS_ALTERNATE_SCREEN
            ),
            " · Alternate screen"
        );
        assert_eq!(
            text_in(Language::English, messages::COMMON_DETAIL_SEPARATOR),
            "; "
        );
    }

    #[test]
    fn embedded_templates_never_interpret_parameter_contents() {
        let detail = r#"/tmp/{ $count }/{ -term }/"quoted"\n{ }"#;
        for (language, prefix) in [
            (Language::English, "Could not create window: "),
            (Language::SimplifiedChinese, "窗口创建失败："),
        ] {
            assert_eq!(
                format_in(
                    language,
                    messages::COMMON_COULD_NOT_CREATE_WINDOW_ERROR,
                    &[("error", detail.into())],
                ),
                format!("{prefix}{detail}")
            );
        }
    }
}
