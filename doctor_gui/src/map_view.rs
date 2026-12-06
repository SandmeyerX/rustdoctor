//! Map panel: mirrors `doctor_cli map`, with a 50-entry preview after writing.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::v_flex;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{
    button::{Button, ButtonVariants},
    input::InputState,
};
use gpui_kit::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _, Task,
    Window, div,
};

use crate::jobs::{MapParams, MapRow, run_map};
use crate::widgets::{error_alert, hint, path_row};

/// Number of source→translation entries shown after generation.
const PREVIEW_LIMIT: usize = 50;

/// Shared state between the worker thread and the polling task.
#[derive(Clone, Default)]
pub struct MapSnapshot {
    pub done: bool,
    pub message: Option<String>,
    pub error: Option<String>,
    pub preview: Vec<MapRow>,
}

pub struct MapView {
    translations_input: Entity<InputState>,
    out_input: Entity<InputState>,
    running: bool,
    message: Option<String>,
    error: Option<String>,
    preview: Vec<MapRow>,
    poll_task: Option<Task<()>>,
}

impl MapView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let translations_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("translations.jsonl"));
        let out_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("translations.map.json"));
        Self {
            translations_input,
            out_input,
            running: false,
            message: None,
            error: None,
            preview: Vec::new(),
            poll_task: None,
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let params = MapParams {
            translations: self.translations_input.read(cx).value().to_string(),
            out: self.out_input.read(cx).value().to_string(),
            preview_limit: PREVIEW_LIMIT,
        };
        if params.translations.trim().is_empty() {
            self.error = Some("missing --translations".to_string());
            cx.notify();
            return;
        }
        if params.out.trim().is_empty() {
            self.error = Some("missing --out".to_string());
            cx.notify();
            return;
        }

        self.running = true;
        self.message = None;
        self.error = None;
        self.preview.clear();

        let snapshot = Arc::new(Mutex::new(MapSnapshot::default()));
        let work_snapshot = Arc::clone(&snapshot);
        let poll_snapshot = Arc::clone(&snapshot);
        std::thread::spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| run_map(&params)));
            let mut snap = work_snapshot.lock().unwrap();
            match result {
                Ok(Ok(outcome)) => {
                    snap.message = Some(outcome.message);
                    snap.preview = outcome.preview;
                }
                Ok(Err(error)) => snap.error = Some(error),
                Err(_) => snap.error = Some("worker panicked".to_string()),
            }
            snap.done = true;
        });

        self.poll_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let snapshot = poll_snapshot.lock().unwrap().clone();
                if snapshot.done {
                    // Move the final state out instead of cloning field by field.
                    this.update(cx, move |panel, _| {
                        panel.running = false;
                        panel.message = snapshot.message;
                        panel.error = snapshot.error;
                        panel.preview = snapshot.preview;
                    })
                    .ok();
                    return;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
            }
        }));
        cx.notify();
    }

    fn preview_row(row: &MapRow) -> impl IntoElement {
        v_flex()
            .gap_0p5()
            .child(
                div()
                    .text_sm()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .child(format!("[{}] {}", row.status, row.path)),
            )
            .child(
                div()
                    .pl_4()
                    .text_sm()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .child(format!("{} → {}", row.source, row.translation)),
            )
    }

    fn render_body(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = v_flex()
            .gap_3()
            .p_4()
            .child(div().text_lg().child("映射 (map)"))
            .child(path_row(
                "translations",
                self.translations_input.clone(),
                "map-translations-browse",
                false,
                cx,
            ))
            .child(path_row(
                "输出 map.json",
                self.out_input.clone(),
                "map-out-browse",
                false,
                cx,
            ));

        if self.running {
            body = body.child(div().text_sm().child("生成中…"));
        } else {
            body = body.child(
                Button::new("map-start")
                    .primary()
                    .label("生成映射")
                    .icon(IconName::Map)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.start(cx);
                    })),
            );
        }

        if let Some(error) = self.error.clone() {
            body = body.child(error_alert(error));
        }
        if let Some(message) = self.message.clone() {
            body = body.child(hint(message, cx));
        }

        if !self.preview.is_empty() {
            let preview_count = self.preview.len();
            body = body.child(
                div()
                    .text_sm()
                    .child(format!("预览（前 {preview_count} 条）")),
            );
            body = body.child(
                v_flex()
                    .gap_1()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .children(self.preview.iter().map(Self::preview_row)),
            );
        }
        body
    }
}

impl Render for MapView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_body(cx)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui_kit::TestAppContext;
    use gpui_kit::test::{TestAppContextExt, TestWindowExt};

    use super::*;
    use crate::test_support::open_root;

    fn build_panel(cx: &mut TestAppContext) -> (gpui_kit::AnyWindowHandle, Entity<MapView>) {
        open_root(cx, |window, cx| cx.new(|cx| MapView::new(window, cx)))
    }

    #[gpui_kit::test]
    async fn map_full_flow_previews_entries(mut cx: &mut TestAppContext) {
        let dir = tempfile::TempDir::new().unwrap();
        let translations = dir.path().join("translations.jsonl");
        crate::test_support::write_translations_jsonl(
            &translations,
            &[
                ("s1", "t1", "ok"),
                ("s2", "t2", "ok"),
                ("s3", "t3", "error"),
            ],
        );
        let out = dir.path().join("map.json");
        let out_string = out.display().to_string();

        let (handle, view) = build_panel(&mut cx);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |panel, cx| {
                panel.translations_input.update(cx, |state, cx| {
                    state.set_value(translations.display().to_string(), window, cx);
                });
                panel.out_input.update(cx, |state, cx| {
                    state.set_value(out_string.clone(), window, cx);
                });
            });
            window.render_frame(cx);
            window.click("map-start", cx);
        })
        .unwrap();

        cx.wait_for(handle, Duration::from_secs(5), |_, cx| {
            let view = view.read(cx);
            !view.running && (view.error.is_some() || view.message.is_some())
        })
        .await;

        let error = cx.read(|cx| view.read(cx).error.clone());
        assert!(error.is_none(), "worker failed: {error:?}");
        let message = cx.read(|cx| view.read(cx).message.clone());
        assert_eq!(
            message.as_deref(),
            Some(format!("wrote 2 entries -> {out_string}").as_str())
        );

        let preview = cx.read(|cx| view.read(cx).preview.clone());
        assert_eq!(preview.len(), 3);
        assert_eq!(preview[0].source, "s1");
        assert_eq!(preview[0].status, "ok");
    }
}
