//! Parts with the markup of `src/shared/components`. Put them inside an element
//! with the class `ref`, where `ui/css/ref.css` lets those classes apply.
//! Labels and hints are text of the dashboard; escape values with `esc` first.
use super::*;

fn button_class(variant: &str, size: &str) -> String {
    let variant = match variant {
        "secondary" => "bg-white/50 hover:bg-white/65 dark:bg-white/10 dark:hover:bg-white/14 border border-border text-text-main",
        "outline" => "bg-transparent border border-border text-text-main hover:bg-black/[0.03] dark:hover:bg-white/[0.05]",
        "ghost" => "text-text-muted hover:bg-black/[0.04] dark:hover:bg-white/[0.06] hover:text-text-main",
        "danger" => "bg-red-600 hover:bg-red-700 text-white",
        _ => "bg-[#e56a4a] hover:bg-[#c24a2f] text-white",
    };
    let size = if size == "sm" { "h-7 px-3 text-xs" } else { "h-9 px-4 text-sm" };
    format!(
        "lg-btn inline-flex items-center justify-center gap-2 font-semibold cursor-pointer whitespace-nowrap transition-all duration-150 ease-out active:scale-[0.97] disabled:opacity-50 disabled:cursor-not-allowed rounded-full {variant} {size}"
    )
}

pub(in crate::ui) fn symbol(name: &str, class: &str) -> String {
    format!(r#"<span class="material-symbols-outlined {class}" aria-hidden="true">{name}</span>"#)
}

/// The inside of a button. `label` is HTML.
fn face(icon: &str, label: &str) -> String {
    if icon.is_empty() { label.into() } else { symbol(icon, "text-[18px]") + label }
}

/// A button for scripts, or with other `attrs`, such as `popovertarget`.
pub(in crate::ui) fn button(variant: &str, size: &str, icon: &str, label: &str, attrs: &str) -> String {
    format!(r#"<button type="button" class="{}" {attrs}>{}</button>"#, button_class(variant, size), face(icon, label))
}

pub(in crate::ui) fn submit(variant: &str, size: &str, icon: &str, label: &str, attrs: &str) -> String {
    format!(r#"<button type="submit" class="{}" {attrs}>{}</button>"#, button_class(variant, size), face(icon, label))
}

/// A dialog behind a button.
pub(super) fn dialog(variant: &str, size: &str, icon: &str, label: &str, title: &str, body: &str) -> String {
    modal(&face(icon, label), &button_class(variant, size), title, body)
}

/// Both buttons at the end of a form in a dialog.
pub(super) fn dialog_buttons(icon: &str, label: &str) -> String {
    format!(
        r#"<div class="grid grid-cols-1 gap-2 sm:grid-cols-2">{}{}</div>"#,
        submit("primary", "md", icon, label, ""),
        button("ghost", "md", "", "Cancel", "data-close")
    )
}

/// A form for the action `action`.
pub(in crate::ui) fn post(action: &str, id: &str, class: &str, body: &str) -> String {
    format!(r#"<form method="post" class="{class}">{}{}{body}</form>"#, hidden("action", action), hidden("id", id))
}

pub(super) fn badge(variant: &str, label: &str, dot: bool) -> String {
    let (class, color) = match variant {
        "primary" => ("bg-brand-500/10 text-brand-700 dark:text-brand-300", "bg-brand-500"),
        "success" => ("bg-green-500/10 text-green-700 dark:text-green-400", "bg-green-500"),
        "error" => ("bg-red-500/10 text-red-700 dark:text-red-400", "bg-red-500"),
        _ => ("bg-surface-2 text-text-muted", "bg-gray-500"),
    };
    let dot = if dot { format!(r#"<span class="size-1.5 rounded-full {color}"></span>"#) } else { String::new() };
    format!(
        r#"<span class="inline-flex items-center gap-1.5 rounded-full font-semibold border border-black/[0.06] dark:border-white/10 px-2 py-0.5 text-[10px] {class}">{dot}{label}</span>"#
    )
}

const FIELD: &str = "w-full py-2.5 px-3.5 text-sm text-text-main rounded-[14px] lg-inset placeholder-text-muted/70";

pub(super) struct Field<'a> {
    pub name: &'a str,
    pub label: &'a str,
    pub kind: &'a str,
    pub value: &'a str,
    pub placeholder: &'a str,
    /// HTML
    pub hint: &'a str,
    pub attrs: &'a str,
}

impl Default for Field<'_> {
    fn default() -> Self {
        Field { name: "", label: "", kind: "text", value: "", placeholder: "", hint: "", attrs: "" }
    }
}

impl Field<'_> {
    pub fn html(&self) -> String {
        let Field { name, label, kind, value, placeholder, hint, attrs } = *self;
        let value = if kind == "password" { String::new() } else { esc(value) };
        let auto = if kind == "password" { r#" autocomplete="off""# } else { "" };
        let hint = if hint.is_empty() { String::new() } else { format!(r#"<span class="text-xs text-text-muted font-normal">{hint}</span>"#) };
        let control = if kind == "textarea" {
            format!(r#"<textarea class="{FIELD}" name="{name}" placeholder="{}" {attrs}>{value}</textarea>"#, lit(placeholder))
        } else {
            format!(r#"<input class="{FIELD}" type="{kind}" name="{name}" value="{value}" placeholder="{}"{auto} {attrs}>"#, lit(placeholder))
        };
        format!(
            r#"<label class="flex flex-col gap-1.5 text-sm font-medium text-text-main min-w-0"><span>{}</span>{control}{hint}</label>"#,
            lit(label)
        )
    }
}

/// A switch that sends its form. `fields` hold the action and the new value.
pub(super) fn switch(title: &str, on: bool, small: bool, fields: &str) -> String {
    let (track, thumb, moved) =
        if small { ("w-8 h-4", "size-3", "translate-x-4") } else { ("w-11 h-6", "size-5", "translate-x-5") };
    format!(
        r#"<form method="post" class="inline-flex shrink-0">{fields}<button type="submit" role="switch" aria-checked="{on}" aria-label="{0}" title="{0}" class="relative inline-flex shrink-0 cursor-pointer rounded-full transition-all duration-300 {track} {1}"><span class="pointer-events-none inline-block rounded-full bg-white shadow-[0_1px_2px_rgba(0,0,0,0.20)] transform transition duration-300 mt-0.5 {thumb} {2}"></span></button></form>"#,
        lit(title),
        if on { "bg-brand-600" } else { "lg-inset" },
        if on { moved } else { "translate-x-0.5" }
    )
}

/// A switch that is a field of a larger form.
pub(super) fn check(name: &str, title: &str, text: &str, on: bool) -> String {
    format!(
        r#"<label class="flex items-center justify-between gap-3 rounded-lg border border-border/50 p-3 cursor-pointer"><span><span class="block font-medium text-sm">{title}</span><span class="block text-xs text-text-muted">{text}</span></span><input type="checkbox" role="switch" name="{name}"{}></label>"#,
        if on { " checked" } else { "" }
    )
}

pub(super) fn card(body: &str) -> String {
    format!(r#"<div class="lg-surface rounded-[18px] p-6 min-w-0">{body}</div>"#)
}

/// The picture of a provider, or the letters that stand for it.
pub(in crate::ui) fn logo(provider: &str, size: u32) -> String {
    let file = match provider {
        "chatgpt" => "openai",
        "minimax-code" | "minimax-code-global" => "minimax",
        // CLI tools
        "cowork" => "claude",
        "devin" => "devin-cli",
        "grok-build" => "grok-cli",
        "kilo" => "kilocode",
        _ => provider,
    };
    let path = ["png", "svg"].map(|kind| format!("/providers/{file}.{kind}")).into_iter().find(|path| asset(path).is_some());
    if let Some(path) = path {
        return format!(
            r#"<img src="{}" alt="" width="{size}" height="{size}" class="object-contain rounded-lg shrink-0" loading="lazy" decoding="async">"#,
            esc(&path)
        );
    }
    let display = ai_provider(provider).map_or(&Value::Null, |p| p.at("display"));
    let color = display.at("color").non_empty().unwrap_or("#6366F1");
    let short = if provider.starts_with("custom-embedding-") { "CE".into() } else { provider.chars().take(2).collect::<String>().to_uppercase() };
    let text = display.at("textIcon").non_empty().unwrap_or(&short);
    format!(
        r#"<span class="inline-flex items-center justify-center font-bold rounded-lg shrink-0" data-i18n-skip style="width:{size}px;height:{size}px;color:{0};background:{0}15;font-size:{1}px">{2}</span>"#,
        esc(color),
        (size * 38 / 100).max(10),
        esc(text)
    )
}
