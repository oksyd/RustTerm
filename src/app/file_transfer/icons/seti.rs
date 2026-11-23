//! Seti shapes from seti-ui. Color pairs follow the VS Code 1.105.1 Seti theme.
use super::Icon;

const BLUE: (u32, u32) = (0x498ba7, 0x519aba);
const GIT: (u32, u32) = (0x3b4b52, 0x41535b);
const GRAY: (u32, u32) = (0x627379, 0x6d8086);
const GREEN: (u32, u32) = (0x7fae42, 0x8dc149);
const IGNORED: (u32, u32) = (0x455155, 0x4d5a5e);
const ORANGE: (u32, u32) = (0xcc6d2e, 0xe37933);
const PINK: (u32, u32) = (0xdd4b78, 0xf55385);
const PURPLE: (u32, u32) = (0x9068b0, 0xa074c4);
const RED: (u32, u32) = (0xb8383d, 0xcc3e44);
const WHITE: (u32, u32) = (0xbfc2c1, 0xd4d7d6);
const YELLOW: (u32, u32) = (0xb7b73b, 0xcbcb41);

macro_rules! associations {
    ($lookup:ident, $examples:ident; $($($key:literal)|+ => ($icon:ident, $ink:ident)),+ $(,)?) => {
        fn $lookup(key: &str, light: bool) -> Option<(Icon, u32)> {
            let (icon, (day, night)) = match key {
                $($($key)|+ => (Icon::$icon, $ink),)+
                _ => return None,
            };
            Some((icon, if light { day } else { night }))
        }

        #[cfg(test)]
        pub(super) const $examples: &[&str] = &[$($($key,)+)+];
    };
}

pub(super) fn known_file(name: &str, extension: Option<&str>, light: bool) -> Option<(Icon, u32)> {
    by_name(name, light).or_else(|| by_extension(extension?, light))
}

pub(super) fn file(name: &str, extension: Option<&str>, light: bool) -> Option<(Icon, u32)> {
    by_name(name, light).or_else(|| by_extension(extension.unwrap_or(""), light))
}

associations! { by_name, NAMES;
    "tsconfig.json" => (SetiTsconfig, BLUE),
    "dockerfile" | "containerfile" => (SetiDocker, BLUE),
    "docker-compose.yml" | "docker-compose.yaml" | "compose.yaml" | "compose.yml" => (SetiDocker, PINK),
    ".dockerignore" => (SetiDocker, IGNORED),
    ".gitignore" | ".gitconfig" | ".gitkeep" | ".gitattributes" | ".gitmodules" => (SetiGit, GIT),
    ".bashrc" | ".bash_profile" | ".profile" | ".zshrc" | ".zprofile" => (SetiShell, GREEN),
    ".env" => (SetiConfig, GRAY),
    "makefile" | "gnumakefile" => (SetiMake, ORANGE),
    "readme" | "readme.md" | "readme.txt" => (SetiInfo, BLUE),
    "license" | "license.md" | "license.txt" => (SetiLicense, YELLOW),
}

associations! { by_extension, EXTENSIONS;
    "" => (SetiDefault, WHITE),
    "c" => (FileC, BLUE),
    "h" => (FileC, PURPLE),
    "cpp" | "cc" | "cxx" => (FileCpp, BLUE),
    "hpp" | "hh" | "hxx" => (FileCpp, PURPLE),
    "cs" => (FileCSharp, BLUE),
    "css" => (FileCss, BLUE),
    "csv" => (FileCsv, GREEN),
    "go" => (SetiGo, BLUE),
    "html" | "htm" => (FileHtml, ORANGE),
    "java" => (FileJava, RED),
    "js" | "cjs" | "mjs" => (FileJavaScript, YELLOW),
    "json" | "jsonc" | "jsonl" => (FileJson, YELLOW),
    "ts" | "cts" | "mts" => (FileTypeScript, BLUE),
    "jsx" | "tsx" => (FileReact, BLUE),
    "kt" | "kts" => (FileKotlin, ORANGE),
    "lua" => (FileLua, BLUE),
    "md" | "markdown" => (FileMarkdown, BLUE),
    "pdf" => (FilePdf, RED),
    "php" => (FilePhp, PURPLE),
    "ps1" | "psm1" => (FilePowerShell, BLUE),
    "py" | "pyi" | "pyw" => (FilePython, BLUE),
    "rb" => (FileRuby, RED),
    "rs" => (FileRust, GRAY),
    "svelte" => (FileSvelte, RED),
    "swift" => (FileSwift, ORANGE),
    "svg" => (FileSvg, PURPLE),
    "vue" => (FileVue, GREEN),
    "yaml" | "yml" => (FileYaml, PURPLE),
    "xml" | "xsl" | "xsd" => (FileXml, ORANGE),
    "doc" | "docx" => (FileWord, BLUE),
    "xls" | "xlsx" => (SetiSpreadsheet, GREEN),
    "svgx" | "gif" | "jpg" | "jpeg" | "png" | "tiff" | "webp" | "avif" | "bmp" | "ico" => (SetiImage, PURPLE),
    "sql" | "db" | "sqlite" | "sqlite3" => (SetiDatabase, PINK),
    "sh" | "bash" | "zsh" | "fish" => (SetiShell, GREEN),
    "jar" => (SetiArchive, RED),
    "zip" | "tar" | "gz" | "tgz" | "xz" | "bz2" | "zst" | "7z" | "rar" | "tar.gz" | "tar.xz" | "tar.bz2" | "tar.zst" => (SetiArchive, GRAY),
    "ini" | "toml" | "config" | "conf" | "cfg" | "properties" | "env" => (SetiConfig, GRAY),
    "mp3" | "wav" | "flac" | "ogg" => (SetiAudio, PURPLE),
    "mp4" | "webm" | "avi" | "mov" | "ogv" | "mpg" => (SetiVideo, PINK),
    "key" | "pem" => (SetiLock, GREEN),
    "txt" => (SetiDefault, WHITE),
}
