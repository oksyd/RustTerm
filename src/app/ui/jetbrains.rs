//! IntelliJ file icons with filename associations, compound suffixes and appearance variants.
macro_rules! path {
    ($file:literal) => {
        concat!("icons/jetbrains/", $file, ".svg")
    };
    ($file:literal, dark) => {
        concat!("icons/jetbrains/", $file, "_dark.svg")
    };
}

macro_rules! asset {
    ($path:expr) => {
        (
            $path,
            include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/", $path)),
        )
    };
}

macro_rules! appearance {
    ($file:literal, $light:expr, dark) => {
        if $light {
            path!($file)
        } else {
            path!($file, dark)
        }
    };
    ($file:literal, $light:expr) => {
        path!($file)
    };
}

#[derive(Clone, Copy, Debug)]
enum Association<'a> {
    Name(&'a str),
    Extension(&'a str),
}

use Association::{Extension, Name};

macro_rules! file_types {
    ($($file:literal $($dark:ident)? => $($kind:ident($($key:literal)|+))|+;)+) => {
        pub(super) const ASSETS: &[(&str, &[u8])] = &[
            $(asset!(path!($file)), $(asset!(path!($file, $dark)),)?)+
            asset!(path!("folder")), asset!(path!("folder", dark)),
            asset!(path!("symlink")), asset!(path!("symlink", dark)),
            asset!(path!("unknown")), asset!(path!("unknown", dark)),
        ];

        fn lookup(key: Association<'_>, light: bool) -> Option<&'static str> {
            match key {
                $($($kind($($key)|+))|+ => Some(appearance!($file, light $(,$dark)?)),)+
                _ => None,
            }
        }

        #[cfg(test)]
        const CASES: &[(Association<'static>, &str)] = &[
            $($($(( $kind($key), path!($file) ),)+)+)+
        ];
    };
}

/// SFTP supplies a basename. Prefer exact names, then the longest known suffix.
pub fn file(name: &str, light: bool) -> Option<&'static str> {
    let basename = match name.split_once('.') {
        Some(("dockerfile" | "containerfile", variant)) if !variant.is_empty() => "dockerfile",
        Some(("compose" | "docker-compose", variant))
            if variant.ends_with(".yaml") || variant.ends_with(".yml") =>
        {
            "compose.yaml"
        }
        _ if name.starts_with(".env.") => ".env",
        _ => name,
    };
    lookup(Name(basename), light).or_else(|| {
        name.match_indices('.')
            .filter(|(index, _)| *index != 0)
            .find_map(|(index, _)| lookup(Extension(&name[index + 1..]), light))
    })
}

pub fn folder(light: bool) -> &'static str {
    appearance!("folder", light, dark)
}
pub fn symlink(light: bool) -> &'static str {
    appearance!("symlink", light, dark)
}
pub fn unknown(light: bool) -> &'static str {
    appearance!("unknown", light, dark)
}

file_types! {
    "actionScript" dark => Extension("as");
    "archive" dark => Extension("zip" | "tar" | "gz" | "tgz" | "xz" | "bz2" | "zst" | "7z" | "rar" | "jar" | "war" | "ear" | "tar.gz" | "tar.xz" | "tar.bz2" | "tar.zst");
    "aspectJ" dark => Extension("aj");
    "astro" dark => Extension("astro");
    "bazel" dark => Extension("bazel" | "bzl") | Name("build" | "workspace");
    "binaryData" dark => Extension("bin" | "o" | "obj" | "so" | "dylib" | "a" | "lib");
    "c" dark => Extension("c");
    "cargo" dark => Name("cargo.toml");
    "cargoLock" dark => Name("cargo.lock");
    "config" dark => Extension("ini" | "cfg" | "conf" | "config" | "env") | Name(".env" | ".gitconfig" | ".gitmodules");
    "cpp" dark => Extension("cpp" | "cc" | "cxx" | "c++" | "ipp" | "tpp");
    "Csharp" dark => Extension("cs" | "csx");
    "css" dark => Extension("css");
    "csv" dark => Extension("csv" | "tsv");
    "database" dark => Extension("db");
    "diagram" dark => Extension("uml");
    "docker" dark => Extension("dockerfile" | "dockerignore") | Name("dockerfile" | "containerfile" | ".dockerignore");
    "dockerCompose" dark => Name("docker-compose.yml" | "docker-compose.yaml" | "compose.yml" | "compose.yaml");
    "dtd" => Extension("dtd");
    "eclipse" => Name(".classpath" | ".project");
    "editorConfig" dark => Extension("editorconfig") | Name(".editorconfig");
    "eslint" dark => Name(".eslintrc" | ".eslintrc.json" | ".eslintrc.yml" | ".eslintrc.yaml" | ".eslintrc.js" | ".eslintrc.cjs" | "eslint.config.js" | "eslint.config.mjs" | "eslint.config.cjs" | "eslint.config.ts" | "eslint.config.mts" | "eslint.config.cts");
    "font" dark => Extension("ttf" | "otf" | "woff" | "woff2");
    "gitignore" => Name(".gitignore" | ".gitattributes");
    "go" dark => Extension("go");
    "goMod" dark => Name("go.mod");
    "goSum" dark => Name("go.sum" | "go.work.sum");
    "goWork" dark => Name("go.work");
    "gradle" dark => Extension("gradle" | "gradle.kts") | Name("gradlew");
    "graphql" dark => Extension("gql" | "graphql" | "graphqls");
    "groovy" dark => Extension("groovy" | "gvy" | "gy" | "gsh");
    "h" dark => Extension("h" | "hh" | "hpp" | "hxx" | "h++");
    "handlebars" dark => Extension("hbs" | "handlebars");
    "hprof" dark => Extension("hprof");
    "htaccess" => Name(".htaccess");
    "html" dark => Extension("htm" | "html");
    "http" => Extension("http" | "rest");
    "i18n" dark => Extension("po" | "pot" | "mo" | "xlf" | "xliff");
    "ideaModule" dark => Extension("iml");
    "idl" dark => Extension("idl");
    "image" dark => Extension("png" | "jpg" | "jpeg" | "gif" | "svg" | "svgx" | "tif" | "tiff" | "bmp" | "webp" | "ico" | "avif");
    "java" dark => Extension("java");
    "javaClass" dark => Extension("class");
    "javaScript" dark => Extension("js" | "cjs" | "mjs");
    "jenkins" => Name("jenkinsfile");
    "jfr" dark => Extension("jfr");
    "json" dark => Extension("json" | "json5" | "jsonc" | "jsonl" | "ndjson");
    "jsonSchema" dark => Extension("schema.json");
    "jsp" dark => Extension("jsp");
    "jspx" dark => Extension("jspx");
    "jsTest" dark => Extension("test.js" | "spec.js" | "test.cjs" | "test.mjs" | "spec.cjs" | "spec.mjs");
    "jsx" dark => Extension("jsx");
    "jsxTest" dark => Extension("test.jsx" | "spec.jsx");
    "jupyter" dark => Extension("ipynb");
    "kotlin" dark => Extension("kt");
    "kotlinScript" dark => Extension("kts");
    "lua" => Extension("lua");
    "makefile" dark => Extension("mk" | "mak") | Name("makefile" | "gnumakefile");
    "manifest" dark => Extension("mf") | Name("manifest.mf");
    "markdown" dark => Extension("md" | "markdown");
    "mavenProject" dark => Extension("pom") | Name("pom.xml");
    "mdx" => Extension("mdx");
    "microsoftWindows" dark => Extension("exe" | "dll" | "bat" | "cmd");
    "npm" dark => Name("package.json" | "package-lock.json" | "npm-shrinkwrap.json" | ".npmrc");
    "patch" dark => Extension("diff" | "patch");
    "pdfFile" => Extension("pdf");
    "perl" dark => Extension("pl" | "pm");
    "php" dark => Extension("php" | "phtml" | "php3" | "php4" | "php5" | "phps");
    "powerShell" dark => Extension("ps1" | "psm1" | "psd1");
    "prettier" dark => Name(".prettierrc" | ".prettierrc.json" | ".prettierrc.yaml" | ".prettierrc.yml" | ".prettierrc.toml" | ".prettierrc.js" | ".prettierrc.cjs" | ".prettierrc.mjs" | "prettier.config.js" | "prettier.config.mjs" | "prettier.config.cjs");
    "properties" dark => Extension("properties");
    "python" dark => Extension("py" | "pyw" | "pyi");
    "regexp" dark => Extension("regexp" | "regex");
    "rst" dark => Extension("rst");
    "ruby" dark => Extension("rb" | "rake" | "gemspec") | Name("gemfile" | "rakefile");
    "rustFile" dark => Extension("rs");
    "scala" dark => Extension("scala" | "sc");
    "shell" dark => Extension("sh" | "bash" | "zsh" | "fish") | Name(".bashrc" | ".profile" | ".bash_profile" | ".zshrc" | ".zprofile");
    "sourceMap" dark => Extension("map");
    "sql" dark => Extension("sql" | "ddl" | "dml");
    "sqlite" dark => Extension("sqlite" | "sqlite3");
    "stylelint" dark => Name(".stylelintrc" | ".stylelintrc.json" | ".stylelintrc.yml" | ".stylelintrc.yaml" | ".stylelintrc.js" | ".stylelintrc.cjs" | "stylelint.config.js" | "stylelint.config.mjs" | "stylelint.config.cjs");
    "svelte" => Extension("svelte");
    "swiftLang" dark => Extension("swift");
    "terraform" dark => Extension("tf" | "tfvars") | Name(".terraform.lock.hcl");
    "text" dark => Extension("txt" | "log") | Name("readme" | "license" | "changelog");
    "toml" dark => Extension("toml");
    "tsTest" dark => Extension("test.ts" | "spec.ts" | "test.mts" | "test.cts" | "spec.mts" | "spec.cts");
    "tsx" dark => Extension("tsx");
    "tsxTest" dark => Extension("test.tsx" | "spec.tsx");
    "typeScript" dark => Extension("ts" | "cts" | "mts") | Name("tsconfig.json");
    "uiForm" dark => Extension("form");
    "vue" => Extension("vue");
    "wasm" => Extension("wasm");
    "wsdl" dark => Extension("wsdl");
    "xhtml" dark => Extension("xhtml" | "xht");
    "xml" dark => Extension("xml" | "xsl" | "xslt");
    "xsd" dark => Extension("xsd");
    "yaml" dark => Extension("yml" | "yaml");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::ui::Assets;
    use gpui::AssetSource;
    use std::{collections::BTreeSet, fs, path::Path};

    #[test]
    fn pinned_platform_file_types_are_available_to_the_browser() {
        // IntelliJ Community acc183fc, platform/icons/src/expui/fileTypes.
        // Scratch files, project contexts, change markers and action icons depend on IDE state.
        let platform = "Csharp actionScript archive aspectJ bazel binaryData c config cpp css csv diagram docker \
            eclipse editorConfig font gitignore gradle graphql groovy h hprof html http i18n ideaModule idl image \
            java javaClass javaScript jenkins jfr json jsonSchema jsp jspx jupyter manifest markdown microsoftWindows \
            patch perl properties regexp rst shell sourceMap sql swiftLang terraform text toml typeScript uiForm \
            unknown vue wsdl xhtml xml xsd yaml";
        let paths: BTreeSet<_> = CASES
            .iter()
            .map(|(_, path)| *path)
            .chain([unknown(true)])
            .collect();
        for stem in platform.split_whitespace() {
            assert!(
                paths.contains(format!("icons/jetbrains/{stem}.svg").as_str()),
                "{stem}"
            );
        }
    }

    #[test]
    fn every_bundled_icon_is_reachable_and_every_association_loads_in_both_appearances() {
        let mut reached = BTreeSet::new();
        for &light in &[true, false] {
            reached.extend([folder(light), symlink(light), unknown(light)]);
            for &(key, light_path) in CASES {
                let name = match key {
                    Extension(ext) => format!("entry.{ext}"),
                    Name(name) => name.to_owned(),
                };
                let actual =
                    file(&name, light).unwrap_or_else(|| panic!("missing icon for {name}"));
                let dark_path = light_path.replace(".svg", "_dark.svg");
                let expected = if !light && Assets.load(&dark_path).unwrap().is_some() {
                    dark_path.as_str()
                } else {
                    light_path
                };
                assert_eq!(actual, expected, "{name}");
                reached.insert(actual);
            }
        }
        for &path in &reached {
            assert!(
                Assets.load(path).unwrap().is_some(),
                "{path} is not embedded"
            );
        }
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/icons/jetbrains");
        let shipped: BTreeSet<_> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| {
                format!(
                    "icons/jetbrains/{}",
                    entry.unwrap().file_name().to_str().unwrap()
                )
            })
            .collect();
        assert_eq!(
            reached
                .into_iter()
                .map(str::to_owned)
                .collect::<BTreeSet<_>>(),
            shipped
        );
    }
}
