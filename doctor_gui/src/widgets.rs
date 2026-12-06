//! Shared UI helpers for the doctor panels.

use gpui_kit::assets::IconName;
use gpui_kit::base::h_flex;
use gpui_kit::component::{
    ActiveTheme as _,
    alert::{Alert, AlertVariant},
    button::{Button, ButtonVariants},
    input::{Input, InputState},
};
use gpui_kit::{
    App, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _, div, px,
};
use rfd::FileDialog;

/// Error-styled alert carrying a core `Result<_, String>` message.
pub fn error_alert(message: impl Into<String>) -> Alert {
    Alert::new("doctor-alert", message.into()).with_variant(AlertVariant::Error)
}

/// Muted hint text under a control.
pub fn hint(text: impl Into<String>, cx: &App) -> impl IntoElement {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

/// Folder browse button that fills `state` from an rfd dialog. Cancelling the
/// dialog is a silent no-op.
///
/// The blocking rfd call must never run inside the click dispatch itself: gpui
/// holds an exclusive `App` borrow while dispatching events, and the native
/// dialog's message pump would reenter that dispatch (`RefCell` panic). It runs
/// from a foreground task instead — scheduled now, but only polled after the
/// current event dispatch has returned.
pub fn browse_button<T: Render>(
    id: &'static str,
    dir_mode: bool,
    state: Entity<InputState>,
    cx: &mut Context<T>,
) -> Button {
    Button::new(id)
        .secondary()
        .icon(IconName::FolderOpen)
        .on_click(cx.listener(move |_, _, window, cx| {
            let picked_state = state.clone();
            window
                .spawn(cx, async move |cx| {
                    let dialog = FileDialog::new();
                    let picked = if dir_mode {
                        dialog.pick_folder()
                    } else {
                        dialog.pick_file()
                    };
                    let Some(path) = picked else {
                        return;
                    };
                    let path = path.display().to_string();
                    cx.update(move |window, cx| {
                        picked_state.update(cx, |state, cx| {
                            state.set_value(path.clone(), window, cx);
                        });
                    })
                    .ok();
                })
                .detach();
        }))
}

/// A labeled row: fixed-width label, growing input, optional trailing control.
// `Entity` is an `Rc` handle and passing it by value is the gpui convention;
// a borrowed parameter would leak its lifetime into the returned element via
// Rust 2024's `impl Trait` capture rules.
#[allow(clippy::needless_pass_by_value)]
pub fn labeled_row(
    label: &'static str,
    state: Entity<InputState>,
    control: impl IntoElement,
) -> impl IntoElement {
    h_flex()
        .items_center()
        .gap_2()
        .child(div().w(px(150.)).flex_shrink_0().text_sm().child(label))
        .child(div().flex_1().child(Input::new(&state)))
        .child(control)
}

/// A labeled path row with a browse button on the right.
pub fn path_row<T: Render>(
    label: &'static str,
    state: Entity<InputState>,
    browse_id: &'static str,
    dir_mode: bool,
    cx: &mut Context<T>,
) -> impl IntoElement {
    let control = browse_button(browse_id, dir_mode, state.clone(), cx);
    labeled_row(label, state, control)
}
