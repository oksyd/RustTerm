//! Shared chrome tokens and embedded vector icons for the compact native UI.
//! Terminal ANSI colors remain owned by the configurable terminal theme.

use rustterm::i18n::messages as i18n_key;
mod components;
pub(super) mod desktop;
pub(super) mod file_icons;
pub(super) mod file_selection;
pub(super) mod file_sort;
pub mod jetbrains;
pub mod metrics;
pub mod popup;
mod preferences;
pub mod prompt;
mod rendering;
mod scroll_area;
mod scrollbar;
pub(crate) mod speed_search;
mod theme;
#[cfg(all(test, target_os = "linux"))]
mod visual_tests;
pub(super) use components::auth_field;
pub use components::{
    auth_heading, checkbox, dialog_surface, dock_footer, dock_section, dock_toolbar, empty_state,
    feedback, form_row, panel_header, setting_row, toggle_row, toggle_row_enabled,
};
pub use preferences::{disclosure, preferences_item, preferences_layout, preferences_navigation};
#[cfg(target_os = "linux")]
pub(crate) use rendering::presentation_interval;
pub(crate) use rendering::{RenderPolicy, frame_interval, power_saving};
pub use theme::{
    Colors, colors, current_theme, file_icon_theme, is_light_theme, set_file_icon_theme, set_theme,
};

pub use scroll_area::scrollable;
pub use scrollbar::{
    SCROLLBAR_WIDTH, ScrollAxis, ScrollMetrics, list_scrollbar, scrollbar, scrollbars,
};

use anyhow::Result;
use gpui::{
    App, AssetSource, ClipboardItem, Context, Div, ElementId, MouseButton, RenderOnce,
    SharedString, Stateful, Svg, Task, Window, div, prelude::*, px, rgb, svg,
};
use rustterm::config::{Connection, SqlEngine};
use rustterm::i18n::tr;
use std::{borrow::Cow, time::Duration};

/// Discard GPUI's pending presses on blur. Keep the same IDs on activation
/// so a click that brings the window forward still reaches its target.
pub(super) fn press_scope(id: &'static str, window: &mut Window, cx: &mut App) -> ElementId {
    struct Scope {
        revision: usize,
        _activation: gpui::Subscription,
    }
    let scope = window.use_keyed_state(id, cx, |window, cx| Scope {
        revision: 0,
        _activation: cx.observe_window_activation(window, |scope: &mut Scope, window, cx| {
            if !window.is_window_active() {
                scope.revision = scope.revision.wrapping_add(1);
                cx.notify();
            }
        }),
    });
    (id, scope.read(cx).revision).into()
}

/// GPUI still calls the first capture listener after a keystroke interceptor
/// consumes an event. Keep the same boundary on windows and native prompts.
pub(super) fn root_key_listener<T: 'static>(
    cx: &Context<T>,
    handler: impl Fn(&mut T, &gpui::KeyDownEvent, &mut Window, &mut Context<T>) + 'static,
) -> impl Fn(&gpui::KeyDownEvent, &mut Window, &mut App) + 'static {
    let listener = cx.listener(handler);
    move |event, window, cx| {
        if !window.default_prevented() {
            listener(event, window, cx);
        }
    }
}

/// Use when an action can put a different target under the same pointer.
/// Keyboard activation and the first click or tap count as one.
pub(super) fn first_click<T: 'static>(
    cx: &Context<T>,
    action: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
        if event.click_count() == 1 {
            action(view, window, cx);
        }
    })
}

/// GPUI arms a click even on keyboard auto-repeat. Only the control that
/// received the initial press may activate on release.
pub(super) fn ignore_activation_repeats<E: InteractiveElement>(element: E) -> E {
    element.capture_key_down(|event, window, cx| {
        if event.is_held && matches!(event.keystroke.key.as_str(), "enter" | "return" | "space") {
            window.prevent_default();
            cx.stop_propagation();
        }
    })
}

/// Keep native wheel axes distinct instead of GPUI's single-axis fallback.
pub fn preserve_scroll_axes<E: Styled>(mut element: E) -> E {
    element.style().restrict_scroll_to_axis = Some(true);
    element.style().allow_concurrent_scroll = Some(true);
    element
}

/// GPUI focuses controls on any mouse button. Keep the edit alive until the
/// control decides what to do, including when a right click has no action.
pub(super) fn preserve_input_focus<E: InteractiveElement>(element: E) -> E {
    element.capture_any_mouse_down(|_, window, _| window.prevent_default())
}

/// A mouse click must leave the current field available for "Keep editing".
/// When a button owns focus, allow the press to cancel its activation key.
pub(super) fn form_actions<'a>(
    fields: impl IntoIterator<Item = &'a gpui::Entity<super::text_input::TextInput>>,
    window: &Window,
    cx: &App,
) -> Div {
    let keep_input_focus = fields.into_iter().any(|field| {
        let input = field.read(cx);
        input.has_pending_input() || input.focus_handle().is_focused(window)
    });
    div().flex().when(keep_input_focus, preserve_input_focus)
}

// GPUI resolves font family names literally; CSS's generic "monospace" is not
// a portable font selection on the Linux text system.
pub const MONOSPACE_FONT: &str = "DejaVu Sans Mono";

pub const TITLE_HEIGHT: f32 = 42.0;
pub const PANE_HEADER_HEIGHT: f32 = 36.0;
pub const STATUS_HEIGHT: f32 = 30.0;
pub const SEARCH_HEIGHT: f32 = 30.0;

// Keep enum, path lookup and embedded bytes in one catalog so a new icon cannot
// be named without supplying the corresponding asset.
macro_rules! icons {
    ($($variant:ident => $file:literal $(for $ext:literal in $ink:ident)?),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Icon { $($variant),+ }

        impl Icon {
            #[cfg(test)]
            pub const FILE_EXTENSIONS: &[&str] = &[$($($ext,)?)+];

            pub const fn path(self) -> &'static str {
                match self { $(Self::$variant => concat!("icons/", $file, ".svg")),+ }
            }

            pub fn for_file_extension(extension: &str, palette: &Colors) -> Option<(Self, u32)> {
                match extension {
                    $($( $ext => Some((Self::$variant, palette.$ink)), )?)+
                    _ => None,
                }
            }
        }

        const ICON_ASSETS: &[(&str, &[u8])] = &[
            $((Icon::$variant.path(), include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/icons/", $file, ".svg")))),+
        ];
    };
}

icons! {
    Logo => "logo",
    Sidebar => "sidebar",
    Terminal => "terminal" for "sh" in success,
    Ssh => "ssh",
    Local => "local",
    Telnet => "telnet",
    Connections => "connections",
    Database => "database" for "db" in teal,
    Redis => "redis",
    Pve => "pve",
    Elasticsearch => "elasticsearch",
    Mysql => "mysql",
    ClickHouse => "clickhouse",
    Postgres => "postgres",
    Sqlite => "sqlite" for "sqlite" in teal,
    Table => "table" for "xlsx" in success,
    View => "view",
    Desktop => "desktop",
    Search => "search",
    History => "history",
    Plus => "plus",
    Close => "close",
    ChevronDown => "chevron-down",
    ChevronRight => "chevron-right",
    ChevronLeft => "chevron-left",
    ChevronUp => "chevron-up",
    SplitHorizontal => "split-horizontal",
    SplitVertical => "split-vertical",
    Settings => "settings" for "ini" in accent,
    Shield => "shield",
    Folder => "folder",
    File => "file",
    FileCode => "file-code",
    FileText => "file-text" for "txt" in muted,
    Archive => "archive" for "zip" in brand,
    Image => "image" for "jpeg" in pink,
    // Seti UI 2d6c5e68, fitted to the 16px grid. See LICENSE.
    FileRust => "seti/rust" for "rs" in brand,
    FilePython => "seti/python" for "py" in blue,
    FileJavaScript => "seti/javascript" for "js" in warning,
    FileTypeScript => "seti/typescript" for "ts" in blue,
    FileReact => "seti/react" for "jsx" in teal,
    FileGo => "seti/go" for "go" in teal,
    FileC => "seti/c" for "c" in blue,
    FileCpp => "seti/cpp" for "cpp" in blue,
    FileCSharp => "seti/c-sharp" for "cs" in accent,
    FileJava => "seti/java" for "java" in brand,
    FileKotlin => "seti/kotlin" for "kt" in accent,
    FileRuby => "seti/ruby" for "rb" in danger,
    FilePhp => "seti/php" for "php" in accent,
    FileLua => "seti/lua" for "lua" in blue,
    FileSwift => "seti/swift" for "swift" in brand,
    FileHtml => "seti/html" for "html" in brand,
    FileCss => "seti/css" for "css" in blue,
    FileVue => "seti/vue" for "vue" in success,
    FileSvelte => "seti/svelte" for "svelte" in brand,
    FileJson => "seti/json" for "json" in warning,
    FileXml => "seti/xml" for "xml" in brand,
    FileYaml => "seti/yml" for "yaml" in accent,
    FileMarkdown => "seti/markdown" for "md" in blue,
    FilePdf => "seti/pdf" for "pdf" in danger,
    FileCsv => "seti/csv" for "csv" in success,
    FilePowerShell => "seti/powershell" for "ps1" in blue,
    FileSvg => "seti/svg" for "svg" in brand,
    FileWord => "seti/word" for "docx" in blue,
    SetiDefault => "seti/default",
    SetiImage => "seti/image",
    SetiConfig => "seti/config",
    SetiArchive => "seti/zip",
    SetiDatabase => "seti/db",
    SetiShell => "seti/shell",
    SetiGo => "seti/go2",
    SetiLicense => "seti/license",
    SetiInfo => "seti/info",
    SetiGit => "seti/git",
    SetiDocker => "seti/docker",
    SetiMake => "seti/makefile",
    SetiLock => "seti/lock",
    SetiAudio => "seti/audio",
    SetiVideo => "seti/video",
    SetiSpreadsheet => "seti/xls",
    SetiTsconfig => "seti/tsconfig",
    // Bootstrap Icons v1.13.1. The upstream notices are included in LICENSE.
    FileJpg => "bootstrap/jpg" for "jpg" in pink,
    FilePng => "bootstrap/png" for "png" in pink,
    FileGif => "bootstrap/gif" for "gif" in pink,
    FileBmp => "bootstrap/bmp" for "bmp" in pink,
    FileTiff => "bootstrap/tiff" for "tiff" in pink,
    FileSql => "bootstrap/sql" for "sql" in teal,
    FileTsx => "bootstrap/tsx" for "tsx" in blue,
    FileYml => "bootstrap/yml" for "yml" in accent,
    FileMp3 => "bootstrap/mp3" for "mp3" in accent,
    FileMp4 => "bootstrap/mp4" for "mp4" in pink,
    FileDoc => "bootstrap/doc" for "doc" in blue,
    FileXls => "bootstrap/xls" for "xls" in success,
    FilePptx => "bootstrap/pptx" for "pptx" in brand,
    Link => "link",
    Unlink => "unlink",
    Edit => "edit",
    Copy => "copy",
    Trash => "trash",
    More => "more",
    Check => "check",
    Key => "key" for "key" in warning,
    Eye => "eye",
    EyeOff => "eye-off",
    Enter => "enter",
    Minimize => "minimize",
    Maximize => "maximize",
    Restore => "restore",
    ExitFullscreen => "exit-fullscreen",
    Refresh => "refresh",
    Upload => "upload",
    Download => "download",
    Resume => "resume",
    Stop => "stop",
    Warning => "warning",
    Disconnect => "disconnect",
    Pulse => "pulse",
    Container => "container",
    Pin => "pin",
    PinFilled => "pin-filled",
}

impl Icon {
    pub fn for_connection(connection: &Connection) -> Self {
        match connection {
            Connection::Redis(_) => Self::Redis,
            Connection::Pve(_) => Self::Pve,
            Connection::Elasticsearch(_) => Self::Elasticsearch,
            Connection::Mysql(_) => Self::Mysql,
            Connection::ClickHouse(_) => Self::ClickHouse,
            Connection::Postgres(_) => Self::Postgres,
            Connection::Sqlite(_) => Self::Sqlite,
            Connection::Rdp(_) => Self::Desktop,
            Connection::Local(_) => Self::Local,
            Connection::Ssh(_) => Self::Ssh,
            Connection::Telnet(_) => Self::Telnet,
        }
    }

    pub const fn for_sql_engine(engine: SqlEngine) -> Self {
        match engine {
            SqlEngine::Mysql => Self::Mysql,
            SqlEngine::ClickHouse => Self::ClickHouse,
            SqlEngine::Postgres => Self::Postgres,
            SqlEngine::Sqlite => Self::Sqlite,
        }
    }

    fn color(self) -> u32 {
        match self {
            Self::Ssh => colors().blue,
            Self::Local => colors().muted,
            Self::Telnet => colors().warning,
            Self::Redis => colors().danger,
            Self::Mysql | Self::ClickHouse => colors().warning,
            Self::Postgres => colors().blue,
            Self::Sqlite | Self::Desktop => colors().teal,
            _ => colors().muted,
        }
    }
}

pub(super) fn label_width(label: &str, size: f32, window: &Window) -> f32 {
    let run = gpui::TextRun {
        len: label.len(),
        font: window.text_style().font(),
        color: rgb(colors().text).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    f32::from(
        window
            .text_system()
            .shape_line(label.to_owned().into(), px(size), &[run], None)
            .width,
    )
}

pub(super) fn display_name(name: &str) -> String {
    if let Some((end, _)) = name.char_indices().nth(512) {
        format!("{}…", escaped_name(&name[..end]))
    } else {
        escaped_name(name).into_owned()
    }
}

pub(super) fn escaped_name(name: &str) -> std::borrow::Cow<'_, str> {
    let escape = |ch: char| {
        ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    if !name.chars().any(escape) {
        return name.into();
    }
    let mut display = String::with_capacity(name.len());
    for ch in name.chars() {
        if escape(ch) {
            display.extend(ch.escape_default());
        } else {
            display.push(ch);
        }
    }
    display.into()
}

/// A 14 px monochrome mask with the glyph’s semantic color.
pub fn icon(glyph: Icon) -> Svg {
    svg()
        .path(glyph.path())
        .size(px(14.0))
        .flex_shrink_0()
        .text_color(rgb(glyph.color()))
}

/// Compact action chrome. The caller attaches the action and supplies a label
/// that includes the shortcut, for example "New terminal · Ctrl+Shift+T".
pub fn icon_button(id: impl Into<ElementId>, glyph: Icon, label: &'static str) -> Stateful<Div> {
    styled_icon_button(id, glyph, label, ButtonStyle::Neutral)
}

pub fn icon_button_with_size(
    id: impl Into<ElementId>,
    glyph: Icon,
    label: &'static str,
    icon_size: f32,
) -> Stateful<Div> {
    icon_button_control(
        id,
        glyph,
        label,
        IconButtonColors::for_style(ButtonStyle::Neutral),
        true,
        icon_size,
    )
}

pub fn icon_button_enabled(
    id: impl Into<ElementId>,
    glyph: Icon,
    label: impl Into<gpui::SharedString>,
    enabled: bool,
) -> Stateful<Div> {
    icon_button_control(
        id,
        glyph,
        label,
        IconButtonColors::for_style(ButtonStyle::Neutral),
        enabled,
        14.,
    )
    .tab_index(0)
    .tab_stop(enabled)
}

pub(super) fn icon_button_with_reason(
    id: impl Into<ElementId>,
    glyph: Icon,
    label: &'static str,
    unavailable: Option<&'static str>,
) -> Stateful<Div> {
    match unavailable {
        None => icon_button(id, glyph, label),
        Some(reason) => {
            icon_button_enabled(id, glyph, format!("{}\n{}", tr(label), tr(reason)), false)
        }
    }
}

#[derive(Clone, Copy)]
pub enum ButtonStyle {
    Neutral,
    Primary,
    Danger,
}

impl ButtonStyle {
    fn focus_border(self, palette: Colors) -> u32 {
        match self {
            Self::Primary => palette.on_accent,
            Self::Danger => palette.danger,
            Self::Neutral => palette.accent,
        }
    }

    fn hover_colors(self) -> (u32, u32) {
        match self {
            Self::Neutral => (colors().hover, colors().text),
            Self::Primary => (colors().accent_hover, colors().on_accent),
            Self::Danger => (colors().danger_bg, colors().danger),
        }
    }
}

/// Resolve colors before constructing the control; interaction styles are installed once.
#[derive(Clone, Copy)]
struct IconButtonColors {
    foreground: u32,
    hover_background: u32,
    hover_foreground: u32,
    focus_background: u32,
    focus_border: u32,
}

impl IconButtonColors {
    fn for_style(style: ButtonStyle) -> Self {
        let (hover_background, hover_foreground) = style.hover_colors();
        let foreground = match style {
            ButtonStyle::Primary => colors().accent,
            _ => colors().muted,
        };
        Self {
            foreground,
            hover_background,
            hover_foreground,
            focus_background: colors().selected,
            focus_border: colors().accent,
        }
    }
}

/// GPUI allows only one hover refinement per element. Choose the variant here,
/// before applying hover, instead of overriding a pre-styled button at the call site.
pub fn styled_icon_button(
    id: impl Into<ElementId>,
    glyph: Icon,
    label: &'static str,
    style: ButtonStyle,
) -> Stateful<Div> {
    icon_button_control(
        id,
        glyph,
        label,
        IconButtonColors::for_style(style),
        true,
        14.,
    )
}

fn icon_button_control(
    id: impl Into<ElementId>,
    glyph: Icon,
    label: impl Into<gpui::SharedString>,
    palette: IconButtonColors,
    enabled: bool,
    icon_size: f32,
) -> Stateful<Div> {
    let label = label.into();
    // Disabled buttons already dim their contents. Start from the same
    // foreground as text buttons so fine icon strokes stay legible.
    let foreground = if enabled {
        palette.foreground
    } else {
        colors().text
    };
    div()
        .id(id)
        .group("icon-button")
        .size(px(metrics::CONTROL))
        .tab_index(0)
        .tab_stop(enabled)
        .when(enabled, ignore_activation_repeats)
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(metrics::RADIUS))
        .border_1()
        .border_color(gpui::rgba(0))
        .focus(move |s| {
            s.bg(rgb(palette.focus_background))
                .border_color(rgb(palette.focus_border))
        })
        .text_color(rgb(foreground))
        .when(enabled, |button| {
            button.cursor_pointer().hover(move |style| {
                style
                    .bg(rgb(palette.hover_background))
                    .text_color(rgb(palette.hover_foreground))
            })
        })
        .when(!enabled, disabled_button)
        .tooltip(move |_, cx| cx.new(|_| Tooltip(tr(label.as_ref()).to_owned())).into())
        .child(
            icon(glyph)
                .size(px(icon_size))
                .text_color(rgb(foreground))
                .when(enabled, |icon| {
                    icon.group_hover("icon-button", move |s| {
                        s.text_color(rgb(palette.hover_foreground))
                    })
                }),
        )
}

pub fn text_button(
    id: impl Into<ElementId>,
    label: &'static str,
    style: ButtonStyle,
) -> Stateful<Div> {
    text_button_control(id, tr(label), style, true)
}

pub fn text_button_enabled(
    id: impl Into<ElementId>,
    label: &'static str,
    style: ButtonStyle,
    enabled: bool,
) -> Stateful<Div> {
    text_button_control(id, tr(label), style, enabled)
}

pub(super) fn text_button_with_reason(
    id: impl Into<ElementId>,
    label: &'static str,
    style: ButtonStyle,
    unavailable: Option<&'static str>,
) -> Stateful<Div> {
    text_button_enabled(id, label, style, unavailable.is_none())
        .when_some(unavailable, |button, reason| {
            button.tooltip(hint(tr(reason)))
        })
}

/// A persistent option uses a quieter selection than a primary action.
pub fn choice_button(
    id: impl Into<ElementId>,
    label: &'static str,
    selected: bool,
    enabled: bool,
) -> Stateful<Div> {
    text_button_enabled(id, label, ButtonStyle::Neutral, enabled)
        .bg(rgb(if selected {
            colors().selected
        } else {
            colors().input
        }))
        .text_color(rgb(if selected {
            colors().accent
        } else {
            colors().muted
        }))
        .border_color(rgb(if selected {
            colors().accent
        } else {
            colors().border
        }))
        .when(selected, |button| {
            button.focus(|s| s.border_color(rgb(colors().text)))
        })
}

fn disabled_button(button: Stateful<Div>) -> Stateful<Div> {
    button
        .opacity(0.4)
        .cursor(gpui::CursorStyle::Arrow)
        .capture_any_mouse_down(|_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .capture_any_mouse_up(|_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .capture_key_down(|event, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "return" | "space") {
                window.prevent_default();
                cx.stop_propagation();
            }
        })
        .capture_key_up(|event, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "return" | "space") {
                window.prevent_default();
                cx.stop_propagation();
            }
        })
}

pub(super) fn text_button_control(
    id: impl Into<ElementId>,
    label: impl Into<gpui::SharedString>,
    style: ButtonStyle,
    enabled: bool,
) -> Stateful<Div> {
    let (hover_bg, hover_fg) = match style {
        ButtonStyle::Neutral => (colors().selected, colors().text),
        _ => style.hover_colors(),
    };
    let (background, foreground) = match style {
        ButtonStyle::Primary => (colors().accent, colors().on_accent),
        ButtonStyle::Danger => (colors().danger_bg, colors().danger),
        ButtonStyle::Neutral => (colors().hover, colors().text),
    };
    div()
        .id(id)
        .tab_index(0)
        .tab_stop(enabled)
        .when(enabled, ignore_activation_repeats)
        .min_h(px(metrics::CONTROL))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(metrics::BODY))
        .px_2()
        .py_1()
        .rounded(px(metrics::RADIUS))
        .border_1()
        .border_color(gpui::rgba(0))
        .focus(|s| s.border_color(rgb(style.focus_border(colors()))))
        .bg(rgb(background))
        .text_color(rgb(foreground))
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|style| style.bg(rgb(hover_bg)).text_color(rgb(hover_fg)))
        })
        .when(!enabled, disabled_button)
        .child(label.into())
}

pub fn connection_address(
    id: impl Into<ElementId>,
    glyph: Icon,
    protocol: &'static str,
    address: String,
    detail: String,
) -> Stateful<Div> {
    let address = match protocol {
        "SSH" => format!("ssh://{address}"),
        "Telnet" => format!("telnet://{address}"),
        "RDP" => format!("rdp://{address}"),
        _ => address,
    };
    let tooltip_address = address.clone();
    let copy_address = address.clone();
    div()
        .id(id)
        .h(px(28.))
        .flex_1()
        .min_w_0()
        .px(px(4.))
        .flex()
        .items_center()
        .gap(px(8.))
        .text_size(px(12.))
        .tooltip(move |_, cx| {
            cx.new(|_| Tooltip(format!("{detail}\n{tooltip_address}")))
                .into()
        })
        .child(icon(glyph))
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_family(MONOSPACE_FONT)
                .text_color(rgb(colors().text))
                .child(address),
        )
        .child(copy_address_button(copy_address))
}

pub(super) fn copy_address_button(text: String) -> impl IntoElement {
    CopyText {
        text,
        label: i18n_key::WORKSPACE_COPY_CONNECTION_ADDRESS,
        copied_label: i18n_key::COMMON_ADDRESS_COPIED,
    }
}

pub(super) fn copy_fingerprint_button(text: String) -> impl IntoElement {
    CopyText {
        text,
        label: i18n_key::WORKSPACE_COPY_FINGERPRINT,
        copied_label: i18n_key::WORKSPACE_FINGERPRINT_COPIED,
    }
}

pub fn copy_error_button(text: String) -> impl IntoElement {
    CopyText {
        text,
        label: i18n_key::COMMON_COPY_ERROR,
        copied_label: i18n_key::COMMON_ERROR_COPIED,
    }
}

pub fn copyable_error(text: String) -> Div {
    copyable_error_with_detail(text.clone(), text)
}

pub fn copyable_error_with_detail(message: String, detail: String) -> Div {
    copyable_error_row(div().min_w_0().whitespace_normal().child(message), detail)
}

pub fn copyable_error_row(message: impl IntoElement, detail: String) -> Div {
    div()
        .min_w_0()
        .flex()
        .items_start()
        .gap(px(6.))
        .child(message)
        .child(copy_error_button(detail))
}

#[derive(Clone, PartialEq, Eq, IntoElement)]
struct CopyText {
    text: String,
    label: &'static str,
    copied_label: &'static str,
}

struct CopyTextState {
    content: CopyText,
    copied: bool,
    reset: Option<Task<()>>,
}

impl RenderOnce for CopyText {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.label, cx, |_, _| CopyTextState {
            content: self.clone(),
            copied: false,
            reset: None,
        });
        state.update(cx, |state, cx| {
            if state.content != self {
                state.content = self;
                state.copied = false;
                state.reset = None;
                cx.notify();
            }
        });
        state
    }
}

impl gpui::Render for CopyTextState {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = self.content.label;
        icon_button(
            label,
            if self.copied { Icon::Check } else { Icon::Copy },
            if self.copied {
                self.content.copied_label
            } else {
                label
            },
        )
        .debug_selector(move || label.into())
        .tab_index(0)
        .size(px(24.))
        .when(self.copied, |button| button.bg(rgb(colors().selected)))
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(cx.listener(|this, _, _, cx| {
            crate::app::clipboard::write(cx, ClipboardItem::new_string(this.content.text.clone()));
            this.copied = true;
            this.reset = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let _ = this.update(cx, |this, cx| {
                    this.copied = false;
                    cx.notify();
                });
            }));
            cx.notify();
            cx.stop_propagation();
        }))
    }
}

pub(super) fn hint(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    let text = text.into();
    move |_, cx| cx.new(|_| Tooltip(text.to_string())).into()
}

pub struct Tooltip(pub String);

impl Render for Tooltip {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        tooltip_surface(self.0.clone(), window)
    }
}

pub(super) fn tooltip_surface(text: impl Into<SharedString>, window: &Window) -> Div {
    let viewport = window.viewport_size();
    div()
        .debug_selector(|| "ui-tooltip".into())
        .px(px(8.0))
        .py(px(4.0))
        .max_w((viewport.width - px(16.)).clamp(px(1.), px(480.)))
        .max_h((viewport.height - px(20.)).max(px(1.)))
        .overflow_hidden()
        .rounded(px(3.0))
        .border_1()
        .border_color(rgb(colors().border))
        .bg(rgb(colors().raised))
        .text_color(rgb(colors().text))
        .text_size(px(11.0))
        .whitespace_normal()
        .child(text.into())
}

/// Assets are part of the executable; installed builds need no working-directory
/// convention or runtime filesystem access to render their controls.
pub struct Assets;

pub const APP_ICON: &str = "io.rustterm.RustTerm.svg";
const APP_ICON_BYTES: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/io.rustterm.RustTerm.svg"
));

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == APP_ICON {
            return Ok(Some(Cow::Borrowed(APP_ICON_BYTES)));
        }
        Ok(ICON_ASSETS
            .iter()
            .chain(jetbrains::ASSETS)
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let directory = path.trim_matches('/');
        Ok(std::iter::once(APP_ICON)
            .chain(
                ICON_ASSETS
                    .iter()
                    .chain(jetbrains::ASSETS)
                    .map(|(name, _)| *name),
            )
            .filter(|name| {
                directory.is_empty()
                    || name
                        .strip_prefix(directory)
                        .is_some_and(|rest| rest.starts_with('/'))
            })
            .map(SharedString::from)
            .collect())
    }
}

/// A text label remains recognizable independently of the tab's group color.
pub fn production_badge() -> Div {
    protection_badge(i18n_key::CONNECTIONS_PRODUCTION)
}

pub fn protection_pending_badge() -> Div {
    protection_badge(i18n_key::CONNECTIONS_PRODUCTION_RECONNECT_REQUIRED)
}

fn protection_badge(label: &'static str) -> Div {
    div()
        .flex_shrink_0()
        .px_1()
        .rounded_sm()
        .text_size(px(10.))
        .text_color(rgb(colors().warning))
        .bg(rgb(colors().surface))
        .child(tr(label))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn shared_controls_require_a_new_press_after_focus_changes(app: &mut gpui::TestAppContext) {
        struct Controls {
            focus: [gpui::FocusHandle; 4],
            clicks: usize,
        }
        impl Render for Controls {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let controls = [
                    icon_button("copy", Icon::Copy, i18n_key::COMMON_COPY),
                    text_button("save", i18n_key::COMMON_SAVE, ButtonStyle::Primary),
                    checkbox("remember", i18n_key::COMMON_SAVE, false),
                    toggle_row("switch", "Switch", None::<Div>, false),
                ];
                div().children(
                    controls
                        .into_iter()
                        .zip(&self.focus)
                        .map(|(control, focus)| {
                            control
                                .track_focus(focus)
                                .on_click(cx.listener(|this, _, _, _| this.clicks += 1))
                        }),
                )
            }
        }
        let (view, cx) = app.add_window_view(|_, cx| Controls {
            focus: std::array::from_fn(|_| cx.focus_handle()),
            clicks: 0,
        });
        let controls = view.read_with(cx, |view, _| view.focus.clone());
        for (index, focus) in controls.iter().enumerate() {
            cx.update(|window, cx| focus.focus(window, cx));
            cx.run_until_parked();
            let key = if index % 2 == 0 { "enter" } else { "space" };
            for fresh in [false, true] {
                if fresh {
                    cx.simulate_keystrokes(key);
                }
                crate::app::repeat_key(cx, key);
                cx.simulate_event(gpui::KeyUpEvent {
                    keystroke: gpui::Keystroke::parse(key).unwrap(),
                });
                assert_eq!(
                    view.read_with(cx, |v, _| v.clicks),
                    index + usize::from(fresh)
                );
            }
        }
    }

    #[test]
    fn primary_focus_is_visible_on_every_theme_including_hover() {
        for theme in rustterm::config::AppTheme::ALL {
            let palette = Colors::for_theme(theme);
            let focus = ButtonStyle::Primary.focus_border(palette);
            for background in [palette.accent, palette.accent_hover] {
                assert!(
                    rustterm::color::contrast(focus, background) >= 3.,
                    "{theme:?}"
                );
            }
        }
    }

    /// These constructors execute GPUI's hover assertion without a window,
    /// display server, graphics device or application event loop.
    #[test]
    fn button_variants_construct_without_duplicate_hover_styles() {
        let _ = icon_button("new-tab", Icon::Plus, "New terminal");
        let _ = styled_icon_button(
            "window-close",
            Icon::Close,
            i18n_key::WORKSPACE_CLOSE_WINDOW,
            ButtonStyle::Danger,
        )
        .w(px(38.))
        .h_full();
        let _ = styled_icon_button(
            ("close", 1usize),
            Icon::Close,
            i18n_key::TERMINAL_CLOSE_PANE,
            ButtonStyle::Danger,
        )
        .w_auto()
        .min_w(px(24.));
        let _ = text_button("save-modal", i18n_key::COMMON_SAVE, ButtonStyle::Primary);
        let _ = text_button(
            "cancel-modal",
            i18n_key::COMMON_CANCEL,
            ButtonStyle::Neutral,
        );
        for enabled in [false, true] {
            let _ = icon_button_enabled("copy-state", Icon::Copy, i18n_key::COMMON_COPY, enabled);
            let _ = text_button_enabled(
                "run-state",
                i18n_key::DATABASE_RUN_SQL,
                ButtonStyle::Primary,
                enabled,
            );
        }
    }
}

/// Reveal a newly focused item once its layout is measured.
pub(super) fn reveal_bounds(
    scroll: &gpui::ScrollHandle,
    bounds: gpui::Bounds<gpui::Pixels>,
    prefer_top: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let viewport = scroll.bounds();
    // Asking for more space than fits alternates between the two edges on every edit.
    let margin = ((viewport.size.height - bounds.size.height) * 0.5).clamp(px(0.), px(6.));
    let top = viewport.top() + margin;
    let bottom = viewport.bottom() - margin;
    let delta = if bounds.top() < top || (prefer_top && bounds.size.height > bottom - top) {
        top - bounds.top()
    } else if bounds.bottom() > bottom {
        bottom - bounds.bottom()
    } else {
        px(0.)
    };
    let mut offset = scroll.offset();
    offset.y = (offset.y + window.pixel_snap(delta)).clamp(-scroll.max_offset().y, px(0.));
    if offset != scroll.offset() {
        let scroll = scroll.clone();
        // Apply the measured offset after layout, even in an idle dialog.
        window.defer(cx, move |window, _| {
            scroll.set_offset(offset);
            window.refresh();
        });
    }
}

/// A row flush with a viewport edge is fully visible. GPUI point hit tests
/// exclude the right and bottom edges, including the row's bottom-right point.
pub(super) fn fully_visible(
    item: gpui::Bounds<gpui::Pixels>,
    viewport: gpui::Bounds<gpui::Pixels>,
) -> bool {
    !item.is_empty()
        && item.top() >= viewport.top()
        && item.left() >= viewport.left()
        && item.bottom() <= viewport.bottom()
        && item.right() <= viewport.right()
}

pub(super) fn row_fully_visible(scroll: &gpui::ScrollHandle, row: usize) -> bool {
    scroll
        .bounds_for_item(row)
        .is_some_and(|item| fully_visible(item + scroll.offset(), scroll.bounds()))
}

// A persistent list follows a visible selection across resizes, but leaves
// the viewport alone if the user has scrolled away from that selection.
pub(super) fn keep_selection_visible<T: 'static>(
    list: gpui::Div,
    scroll: &gpui::ScrollHandle,
    row: usize,
    cx: &Context<T>,
) -> gpui::Div {
    if row_fully_visible(scroll, row) {
        reveal_on_resize(list, scroll, row, cx)
    } else {
        list
    }
}

// GPUI resolves scroll_to_item against the previous viewport. A newly shown
// or resized list may need one more reveal after its actual bounds are known.
pub(super) fn reveal_on_resize<T: 'static>(
    list: gpui::Div,
    scroll: &gpui::ScrollHandle,
    index: usize,
    cx: &Context<T>,
) -> gpui::Div {
    let scroll = scroll.clone();
    let previous = scroll.bounds();
    let view = cx.entity_id();
    list.on_children_prepainted(move |_, _, cx| {
        let bounds = scroll.bounds();
        if bounds != previous
            && let Some(item) = scroll.bounds_for_item(index)
            && !fully_visible(item + scroll.offset(), bounds)
        {
            scroll.scroll_to_item(index);
            cx.defer(move |cx| cx.notify(view));
        }
    })
}

/// At the top, show new arrivals. Elsewhere, keep the first surviving
/// visible row in place, including its partially scrolled pixels.
#[derive(Clone, Copy)]
pub(super) struct RowViewport {
    pub offset: f32,
    pub height: f32,
    pub row_height: f32,
}

impl RowViewport {
    pub fn read(scroll: &gpui::ScrollHandle, row_height: f32) -> Self {
        Self {
            offset: (-f32::from(scroll.offset().y)).max(0.),
            height: f32::from(scroll.bounds().size.height),
            row_height,
        }
    }

    pub fn anchor_rows(&self, count: usize) -> std::ops::Range<usize> {
        if self.offset == 0. {
            return 0..0;
        }
        let first = ((self.offset / self.row_height) as usize).min(count);
        let end = ((self.offset + self.height) / self.row_height).ceil() as usize;
        first..end.max(first + 1).min(count)
    }

    pub fn restore(
        &self,
        count: usize,
        positions: impl ExactSizeIterator<Item = Option<usize>>,
    ) -> f32 {
        // Empty lists have no layout pass to clamp a previous scroll offset.
        if count == 0 || positions.len() == 0 {
            return 0.;
        }
        for (i, position) in positions.enumerate() {
            if let Some(row) = position {
                let y = (row as f32 - i as f32) * self.row_height + self.offset % self.row_height;
                return y.max(0.);
            }
        }
        self.offset
    }
}

/// A virtual list only lays out its visible children. Exclude clipped rows
/// at both edges so keyboard actions have a fully visible target.
pub(super) fn visible_uniform_rows(
    scroll: &gpui::UniformListScrollHandle,
    height: gpui::Pixels,
) -> std::ops::Range<usize> {
    let list = scroll.0.borrow();
    let viewport = list.base_handle.bounds();
    if viewport.is_empty() {
        return 0..0;
    }
    let top = -list.base_handle.offset().y;
    let first = (top / height).ceil() as usize;
    let end = ((top + viewport.size.height) / height).floor() as usize;
    first..end.max(first)
}

/// GPUI applies Nearest against the incoming viewport. Only carry a row
/// across layout if it is visible now and no explicit scroll is queued.
pub(super) fn keep_uniform_selection_visible(
    scroll: &gpui::UniformListScrollHandle,
    row: Option<usize>,
    height: gpui::Pixels,
) {
    let Some(row) = row else { return };
    if scroll.0.borrow().deferred_scroll_to_item.is_none()
        && visible_uniform_rows(scroll, height).contains(&row)
    {
        scroll.scroll_to_item(row, gpui::ScrollStrategy::Nearest);
    }
}

pub(super) fn ensure_uniform_selection_visible<T: 'static>(
    scroll: &gpui::UniformListScrollHandle,
    row: usize,
    height: gpui::Pixels,
    cx: &mut gpui::Context<T>,
) -> bool {
    if visible_uniform_rows(scroll, height).contains(&row) {
        return true;
    }
    scroll.scroll_to_item(row, gpui::ScrollStrategy::Center);
    cx.notify();
    false
}

pub(super) fn page_rows(scroll: &gpui::UniformListScrollHandle, row_height: f32) -> usize {
    let height = scroll.0.borrow().base_handle.bounds().size.height;
    (f32::from(height) / row_height).floor().max(1.) as usize
}

/// Keep a missing anchor on its original side of the selection, even if
/// the cursor disappeared too. Both iterators follow the displayed order.
pub(super) fn restore_selection_anchor<T: Eq>(
    anchor: T,
    mut previous: impl DoubleEndedIterator<Item = T>,
    cursor: Option<usize>,
    mut remaining: impl DoubleEndedIterator<Item = usize>,
) -> Option<usize> {
    if let Some(cursor) = cursor {
        return opposite_selection_edge(cursor, remaining);
    }
    if previous.next()? == anchor {
        remaining.next()
    } else if previous.next_back()? == anchor {
        remaining.next_back()
    } else {
        None
    }
}

/// Never promote an unrelated row to a range endpoint.
pub(super) fn opposite_selection_edge(
    known: usize,
    mut selected: impl DoubleEndedIterator<Item = usize>,
) -> Option<usize> {
    let first = selected.next()?;
    let last = selected.next_back().unwrap_or(first);
    if known == first {
        Some(last)
    } else if known == last {
        Some(first)
    } else {
        None
    }
}

/// A held key can continue moving through a list. If the selection was
/// invalidated, choosing a replacement requires a fresh press.
pub(super) fn can_move_selection(event: &gpui::KeyDownEvent, current: Option<usize>) -> bool {
    !event.is_held || current.is_some()
}

/// Move by the minimum distance for a single step. Keep context around a page jump.
pub(super) fn navigation_scroll(key: &str) -> gpui::ScrollStrategy {
    match key {
        "up" | "down" => gpui::ScrollStrategy::Nearest,
        _ => gpui::ScrollStrategy::Center,
    }
}

/// Destination in a list of selectable rows. Section headings are excluded by the caller.
pub(super) fn list_destination(
    key: &str,
    current: Option<usize>,
    len: usize,
    page: usize,
) -> Option<usize> {
    let last = len.checked_sub(1)?;
    let index = current.unwrap_or(0).min(last);
    Some(match key {
        "home" => 0,
        "end" => last,
        "up" => index.saturating_sub(1),
        "down" => index
            .saturating_add(usize::from(current.is_some()))
            .min(last),
        "pageup" | "page-up" => index.saturating_sub(page.max(1)),
        "pagedown" | "page-down" => index.saturating_add(page.max(1)).min(last),
        _ => return None,
    })
}

#[cfg(test)]
mod list_navigation_tests {
    use super::*;

    #[test]
    fn rows_flush_with_the_viewport_are_visible_but_clipped_rows_are_not() {
        use gpui::{Bounds, point, size};
        let viewport = Bounds::new(point(px(5.), px(8.)), size(px(100.), px(64.)));
        let row = Bounds::new(point(px(5.), px(40.)), size(px(100.), px(32.)));
        assert!(fully_visible(row, viewport));
        assert!(!fully_visible(row + point(px(0.), px(1.)), viewport));
        assert!(!fully_visible(row + point(px(-1.), px(0.)), viewport));
        for collapsed in [size(px(100.), px(0.)), size(px(0.), px(32.))] {
            assert!(!fully_visible(Bounds::new(row.origin, collapsed), viewport));
        }
    }

    #[test]
    fn keyboard_list_navigation_starts_at_the_first_row_and_stops_at_each_edge() {
        assert_eq!(list_destination("down", None, 3, 5), Some(0));
        assert_eq!(list_destination("down", Some(0), 3, 5), Some(1));
        assert_eq!(list_destination("page-down", Some(1), 3, 5), Some(2));
        assert_eq!(list_destination("up", Some(0), 3, 5), Some(0));
        assert_eq!(list_destination("up", Some(1), 0, 5), None);
        assert_eq!(list_destination("tab", Some(1), 3, 5), None);
    }
}
