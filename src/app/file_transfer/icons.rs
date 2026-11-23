mod seti;

use super::{Icon, SftpEntry, display_name, ui};
use gpui::{AnyElement, FontWeight, div, prelude::*, px, rgb};
use rustterm::config::SftpIconTheme;

pub(super) const WIDTH: f32 = 40.;
const SIZE: f32 = 16.;

#[derive(Debug, PartialEq, Eq)]
enum FileMark {
    Glyph(Icon),
    Image(&'static str),
    Extension(String),
}

pub(super) fn marker(entry: &SftpEntry, theme: SftpIconTheme) -> AnyElement {
    let colors = ui::colors();
    let base = render(entry_icon(entry, theme, &colors), &colors);
    if entry.is_symlink && theme == SftpIconTheme::JetBrains {
        return div()
            .relative()
            .size(px(SIZE))
            .child(base)
            .child(
                gpui::img(ui::jetbrains::symlink(ui::is_light_theme()))
                    .absolute()
                    .top_0()
                    .left_0()
                    .size(px(SIZE)),
            )
            .into_any_element();
    }
    base
}

pub(in crate::app) fn sample_icon(name: &str, theme: SftpIconTheme) -> AnyElement {
    let colors = ui::colors();
    render(
        file_mark(name, theme, ui::is_light_theme(), &colors),
        &colors,
    )
}

fn render((mark, ink): (FileMark, u32), colors: &ui::Colors) -> AnyElement {
    match mark {
        FileMark::Image(path) => gpui::img(path).size(px(SIZE)).into_any_element(),
        FileMark::Glyph(icon) => ui::icon(icon)
            .size(px(SIZE))
            .text_color(rgb(ink))
            .into_any_element(),
        FileMark::Extension(label) => div()
            .min_w_0()
            .max_w(px(WIDTH))
            .truncate()
            .px(px(3.))
            .rounded(px(3.))
            .border_1()
            .border_color(rgb(colors.border))
            .text_color(rgb(ink))
            .text_size(px(9.))
            .line_height(px(14.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(label)
            .into_any_element(),
    }
}

fn entry_icon(entry: &SftpEntry, theme: SftpIconTheme, c: &ui::Colors) -> (FileMark, u32) {
    let light = ui::is_light_theme();
    if entry.is_symlink && theme != SftpIconTheme::JetBrains {
        return (FileMark::Glyph(Icon::Link), c.accent);
    }
    if entry.is_dir {
        return match theme {
            SftpIconTheme::JetBrains => (FileMark::Image(ui::jetbrains::folder(light)), c.muted),
            _ => (FileMark::Glyph(Icon::Folder), c.warning),
        };
    }
    let mark = file_mark(&entry.name, theme, light, c);
    if entry.is_symlink && matches!(mark.0, FileMark::Extension(_)) {
        return (FileMark::Image(ui::jetbrains::unknown(light)), c.muted);
    }
    mark
}

fn file_mark(name: &str, theme: SftpIconTheme, light: bool, c: &ui::Colors) -> (FileMark, u32) {
    let name = name.to_ascii_lowercase();
    let ext = file_extension(&name);
    let rustterm = || match ext {
        Some(ext) => Icon::for_file_extension(ext, c),
        None => rustterm_basename(&name, c),
    };
    let icon = match theme {
        SftpIconTheme::RustTerm => rustterm(),
        SftpIconTheme::VsCodeSeti => seti::file(&name, ext, light),
        SftpIconTheme::JetBrains => {
            if let Some(path) = ui::jetbrains::file(&name, light) {
                return (FileMark::Image(path), c.muted);
            }
            rustterm().or_else(|| seti::known_file(&name, ext, light))
        }
    };
    if let Some((icon, ink)) = icon {
        return (FileMark::Glyph(icon), ink);
    }
    match ext {
        Some(ext) => (
            FileMark::Extension(display_name(&ext.to_ascii_uppercase())),
            c.muted,
        ),
        None if theme == SftpIconTheme::JetBrains => {
            (FileMark::Image(ui::jetbrains::unknown(light)), c.muted)
        }
        None => (FileMark::Glyph(Icon::File), c.muted),
    }
}

fn rustterm_basename(name: &str, c: &ui::Colors) -> Option<(Icon, u32)> {
    Some(match name {
        "dockerfile" | "containerfile" => (Icon::Container, c.blue),
        ".profile" | ".bashrc" | ".bash_profile" | ".zshrc" | ".zprofile" => {
            (Icon::Terminal, c.success)
        }
        ".gitignore" | ".gitattributes" | ".editorconfig" | ".dockerignore" | ".env" => {
            (Icon::Settings, c.accent)
        }
        "authorized_keys" | "known_hosts" => (Icon::Key, c.warning),
        "readme" | "license" | "changelog" => (Icon::FileText, c.muted),
        "makefile" => (Icon::FileCode, c.blue),
        _ => return None,
    })
}

// SFTP basenames use remote path rules on both Windows and Linux clients.
fn file_extension(name: &str) -> Option<&str> {
    let (stem, extension) = name.rsplit_once('.')?;
    if stem.is_empty() || extension.is_empty() {
        return None;
    }
    if matches!(extension, "gz" | "xz" | "bz2" | "zst")
        && let Some(prefix) = stem.strip_suffix(".tar")
    {
        return name.get(prefix.len() + 1..);
    }
    Some(extension)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mark(name: &str, is_dir: bool, is_symlink: bool) -> FileMark {
        let entry = SftpEntry {
            name: name.into(),
            path: format!("/{name}"),
            is_dir,
            is_symlink,
            size: 0,
            modified: None,
        };
        entry_icon(&entry, SftpIconTheme::RustTerm, &ui::colors()).0
    }

    #[test]
    fn theme_choice_selects_the_upstream_file_artwork_in_both_appearances() {
        use rustterm::config::SftpIconTheme::*;
        let colors = ui::colors();
        for light in [false, true] {
            let resolve = |name, theme| file_mark(name, theme, light, &colors);
            assert_eq!(
                resolve("MAIN.PY", VsCodeSeti),
                (
                    FileMark::Glyph(Icon::FilePython),
                    if light { 0x498ba7 } else { 0x519aba }
                )
            );
            assert_eq!(
                resolve("MAIN.PY", JetBrains).0,
                FileMark::Image(if light {
                    "icons/jetbrains/python.svg"
                } else {
                    "icons/jetbrains/python_dark.svg"
                })
            );
            for name in ["main.rs", "LIB.RS"] {
                assert_eq!(
                    resolve(name, JetBrains).0,
                    FileMark::Image(if light {
                        "icons/jetbrains/rustFile.svg"
                    } else {
                        "icons/jetbrains/rustFile_dark.svg"
                    })
                );
            }
            assert_ne!(
                resolve("README.md", VsCodeSeti).0,
                resolve("notes.md", VsCodeSeti).0
            );
            for theme in [RustTerm, VsCodeSeti, JetBrains] {
                assert_eq!(
                    resolve("backup.unlisted", theme).0,
                    FileMark::Extension("UNLISTED".into())
                );
            }
        }
    }

    #[test]
    fn jetbrains_files_use_their_type_icons_before_the_extension_badge() {
        for light in [true, false] {
            let resolve =
                |name: &str| file_mark(name, SftpIconTheme::JetBrains, light, &ui::colors()).0;
            for (name, artwork) in [
                ("index.TS", "typeScript"),
                ("button.jsx", "jsx"),
                ("button.test.tsx", "tsxTest"),
                ("main.go", "go"),
                ("app.php", "php"),
                ("script.rb", "ruby"),
                ("query.sql", "sql"),
                ("schema.xsd", "xsd"),
                ("Cargo.lock", "cargoLock"),
                ("manual.PDF", "pdfFile"),
                ("Makefile", "makefile"),
                ("component.CPP", "cpp"),
                ("Store.cs", "Csharp"),
                ("Main.swift", "swiftLang"),
                ("Dockerfile.release", "docker"),
                ("docker-compose.dev.yaml", "dockerCompose"),
            ] {
                let FileMark::Image(path) = resolve(name) else {
                    panic!("{name} has no JetBrains artwork");
                };
                assert!(
                    path == format!("icons/jetbrains/{artwork}.svg")
                        || (!light && path == format!("icons/jetbrains/{artwork}_dark.svg")),
                    "{name}: {path}"
                );
            }
            let mut shared = std::collections::BTreeSet::new();
            for &ext in Icon::FILE_EXTENSIONS
                .iter()
                .chain(seti::EXTENSIONS)
                .filter(|ext| !ext.is_empty())
            {
                match resolve(&format!("entry.{ext}")) {
                    FileMark::Image(path) => {
                        assert_ne!(path, ui::jetbrains::unknown(light), "{ext}")
                    }
                    FileMark::Glyph(_) => {
                        shared.insert(ext);
                    }
                    other => panic!("{ext} has no file-type icon: {other:?}"),
                }
            }
            // A newly known type or a lost native association requires an explicit review.
            assert_eq!(
                shared,
                "avi doc docx flac key mov mp3 mp4 mpg ogg ogv pem pptx wav webm xls xlsx"
                    .split_whitespace()
                    .collect()
            );
            for &name in seti::NAMES {
                let icon = resolve(name);
                assert!(
                    !matches!(icon, FileMark::Extension(_) | FileMark::Glyph(Icon::File)),
                    "{name}"
                );
                assert_ne!(
                    icon,
                    FileMark::Image(ui::jetbrains::unknown(light)),
                    "{name}"
                );
            }
            assert_eq!(resolve("Dockerfile"), resolve("Dockerfile.release"));
            assert_eq!(resolve("unknown.zzq"), FileMark::Extension("ZZQ".into()));
        }
    }

    #[test]
    fn different_suffixes_in_one_directory_have_distinct_marks() {
        let mut marks = Vec::new();
        for name in [
            "file.rs",
            "file.py",
            "file.js",
            "file.ts",
            "file.json",
            "file.yaml",
            "file.toml",
            "file.sql",
            "file.sqlite",
            "file.png",
            "file.jpg",
            "file.zip",
            "file.tar.gz",
            "file.gz",
            "file.abc",
            "file.xyz",
        ] {
            let mark = mark(name, false, false);
            assert!(
                !marks.contains(&mark),
                "{name} reuses a previous suffix's mark"
            );
            marks.push(mark);
        }
    }

    #[test]
    fn file_marks_respect_remote_metadata_and_case_insensitive_suffixes() {
        for (name, is_dir, is_symlink, expected) in [
            ("启动.SH", false, false, Icon::Terminal),
            ("目录.PY", false, false, Icon::FilePython),
            ("config.Json", false, false, Icon::FileJson),
            ("data.SQL", false, false, Icon::FileSql),
            ("photo.PNG", false, false, Icon::FilePng),
            ("photo.jpg", false, false, Icon::FileJpg),
            ("compose.yaml", false, false, Icon::FileYaml),
            ("Dockerfile", false, false, Icon::Container),
            (".bashrc", false, false, Icon::Terminal),
            ("README", false, false, Icon::FileText),
            ("unknown", false, false, Icon::File),
            (".hidden", false, false, Icon::File),
            ("file.", false, false, Icon::File),
            ("folder.py", true, false, Icon::Folder),
            ("shortcut.sh", false, true, Icon::Link),
            ("linked-directory", true, true, Icon::Link),
        ] {
            assert_eq!(
                mark(name, is_dir, is_symlink),
                FileMark::Glyph(expected),
                "{name}"
            );
        }
        for (name, expected) in [
            ("备份.tar.GZ", "TAR.GZ"),
            ("file.Toml", "TOML"),
            (".config.test.new", "NEW"),
            ("file.a\nb", "A\\nB"),
        ] {
            assert_eq!(
                mark(name, false, false),
                FileMark::Extension(expected.into()),
                "{name}"
            );
        }
    }
}
