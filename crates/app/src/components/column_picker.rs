//! `Components/ColumnPicker.razor`: "Columns" button with a checkbox list of
//! the table's columns. Stateless: the page owns which columns are visible and
//! where that is remembered.

use dioxus::prelude::*;

use crate::browser;

#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub id: &'static str,
    pub label: &'static str,
    pub visible: bool,
    pub locked: bool,
}

#[component]
pub fn ColumnPicker(
    columns: Vec<Choice>,
    on_toggle: EventHandler<&'static str>,
    on_reset: EventHandler<()>,
) -> Element {
    let mut open = use_signal(|| false);
    let mut focus_menu = use_signal(|| false);

    // Move focus into the menu so Tab walks the checkboxes next.
    use_effect(move || {
        if focus_menu() {
            focus_menu.set(false);
            browser::focus_selector("#column-picker-menu");
        }
    });

    let mut close = move || {
        open.set(false);
        browser::focus_selector(".column-picker-toggle");
    };

    rsx! {
        div {
            class: "column-picker",
            onkeydown: crate::platform::on_ui(move |e: KeyboardEvent| {
                if open() && e.key() == Key::Escape {
                    close();
                }
            }),
            button {
                r#type: "button",
                class: "column-picker-toggle",
                aria_haspopup: "true",
                aria_expanded: if open() { "true" } else { "false" },
                aria_controls: "column-picker-menu",
                aria_label: "Columns",
                title: "Choose the visible columns",
                onclick: crate::platform::on_ui(move |_| {
                    let now = !open();
                    open.set(now);
                    focus_menu.set(now);
                }),
                // On a phone-narrow header only the icon shows.
                span { class: "column-picker-icon", aria_hidden: "true", "▥" }
                span { class: "button-label", "Columns " }
                span { aria_hidden: "true", "▾" }
            }
            if open() {
                // Click anywhere outside the menu closes it.
                div { class: "column-picker-backdrop", onclick: crate::platform::on_ui(move |_| close())}
                div {
                    id: "column-picker-menu",
                    class: "column-picker-menu",
                    role: "group",
                    aria_label: "Visible columns",
                    tabindex: "-1",
                    for column in columns {
                        label {
                            key: "{column.id}",
                            class: if column.locked { "column-picker-option locked" } else { "column-picker-option " },
                            title: if column.locked { "Always shown" },
                            input {
                                r#type: "checkbox",
                                "data-col": column.id,
                                checked: column.visible,
                                disabled: column.locked,
                                onchange: crate::platform::on_ui(move |_| on_toggle.call(column.id)),
                            }
                            span { "{column.label}" }
                        }
                    }
                    button {
                        r#type: "button",
                        class: "column-picker-reset",
                        onclick: crate::platform::on_ui(move |_| on_reset.call(())),
                        "Reset to default"
                    }
                }
            }
        }
    }
}
