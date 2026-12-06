mod assets;
mod extract_view;
mod jobs;
mod map_view;
mod translate_view;
mod widgets;

use gpui_kit::{
    AppContext as _, Bounds, Context, Entity, IntoElement, ParentElement as _, Render, Size,
    Styled as _, Window, WindowBounds, WindowOptions,
    assets::IconName,
    base::{h_flex, v_flex},
    component::{
        scroll::ScrollableElement,
        sidebar::{Sidebar, SidebarMenu, SidebarMenuItem, SidebarToggleButton},
    },
    px,
};

use crate::assets::AppAssets;
use crate::extract_view::ExtractView;
use crate::map_view::MapView;
use crate::translate_view::TranslateView;

#[derive(Default)]
enum View {
    #[default]
    Extract,
    Translate,
    Map,
}

struct RustDoctor {
    current_view: View,
    collapsed: bool,
    extract: Option<Entity<ExtractView>>,
    translate: Option<Entity<TranslateView>>,
    map: Option<Entity<MapView>>,
}

impl RustDoctor {
    fn render_sidebar(&mut self, _win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Sidebar::new("sidebar")
            .collapsible(true)
            .collapsed(self.collapsed)
            .header(
                SidebarToggleButton::new()
                    .collapsed(self.collapsed)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.collapsed = !this.collapsed;
                        cx.notify();
                    })),
            )
            .child(
                SidebarMenu::new()
                    .child(
                        SidebarMenuItem::new("Extract")
                            .active(matches!(self.current_view, View::Extract))
                            .icon(IconName::Scissors)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.current_view = View::Extract;
                                cx.notify();
                            })),
                    )
                    .child(
                        SidebarMenuItem::new("Translate")
                            .active(matches!(self.current_view, View::Translate))
                            .icon(IconName::Languages)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.current_view = View::Translate;
                                cx.notify();
                            })),
                    )
                    .child(
                        SidebarMenuItem::new("Map")
                            .active(matches!(self.current_view, View::Map))
                            .icon(IconName::Map)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.current_view = View::Map;
                                cx.notify();
                            })),
                    ),
            )
    }

    fn render_view(&mut self, win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.current_view {
            View::Extract => {
                let panel = self
                    .extract
                    .get_or_insert_with(|| cx.new(|cx| ExtractView::new(win, cx)));
                v_flex()
                    .size_full()
                    .overflow_y_scrollbar()
                    .child(panel.clone())
            }
            View::Translate => {
                let panel = self
                    .translate
                    .get_or_insert_with(|| cx.new(|cx| TranslateView::new(win, cx)));
                v_flex()
                    .size_full()
                    .overflow_y_scrollbar()
                    .child(panel.clone())
            }
            View::Map => {
                let panel = self
                    .map
                    .get_or_insert_with(|| cx.new(|cx| MapView::new(win, cx)));
                v_flex()
                    .size_full()
                    .overflow_y_scrollbar()
                    .child(panel.clone())
            }
        }
    }
}

impl Render for RustDoctor {
    fn render(&mut self, win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .size_full()
            .child(self.render_sidebar(win, cx))
            .child(self.render_view(win, cx))
    }
}

fn main() {
    let app = gpui_kit::application().with_assets(AppAssets);
    app.run(|app| {
        gpui_kit::init(app);

        let win_opt = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                Size {
                    width: px(900.),
                    height: px(640.),
                },
                app,
            ))),
            ..Default::default()
        };
        app.open_window(win_opt, |_win, app| {
            app.new(|_ctx| RustDoctor {
                current_view: View::default(),
                collapsed: false,
                extract: None,
                translate: None,
                map: None,
            })
        })
        .unwrap();
    });
}

/// Headless test helpers shared by the panel `#[cfg(test)]` modules.
#[cfg(test)]
pub(crate) mod test_support {
    use std::fs;
    use std::io::Write as _;
    use std::path::Path;

    use gpui_kit::{
        AnyWindowHandle, App, Bounds, Entity, Render, TestAppContext, Window, WindowBounds,
        WindowOptions,
    };

    /// Opens a headless window whose root view is built by `build`, mirroring
    /// the official gpui-kit test fixtures. Returns the window handle and the
    /// root entity so tests can drive and inspect it directly.
    pub fn open_root<V, F>(cx: &mut TestAppContext, build: F) -> (AnyWindowHandle, Entity<V>)
    where
        V: Render + 'static,
        F: FnOnce(&mut Window, &mut App) -> Entity<V>,
    {
        cx.update(gpui_kit::init);
        cx.update(|app| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::maximized(None, app))),
                    ..Default::default()
                },
                app,
                build,
            )
            .expect("open test window")
        })
    }

    /// Writes a minimal units.jsonl; only the non-optional `Unit` fields are
    /// emitted (`span` and `crate_version` deserialize to `None`).
    pub fn write_units_jsonl(path: &Path, sources: &[(&str, &str)]) {
        let mut file = fs::File::create(path).unwrap();
        for (id, source) in sources {
            writeln!(
                file,
                r#"{{"id":"{id}","path":"crate::{id}","kind":"function","signature":"","source":"{source}","crate_name":"fixture"}}"#
            )
            .unwrap();
        }
    }

    /// Writes a translations.jsonl; rows are (source, translation, status).
    pub fn write_translations_jsonl(path: &Path, rows: &[(&str, &str, &str)]) {
        let mut file = fs::File::create(path).unwrap();
        for (index, (source, translation, status)) in rows.iter().enumerate() {
            writeln!(
                file,
                r#"{{"id":"t{index}","path":"crate::t{index}","kind":"function","source":"{source}","translation":"{translation}","status":"{status}"}}"#
            )
            .unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use gpui_kit::test::TestWindowExt;

    use super::*;
    use crate::test_support::open_root;

    /// The root entity wires the sidebar to lazily created panels. Sidebar
    /// items all render under the shared id "sidebar-item" (gpui-component),
    /// so the switch is driven through `current_view` and verified by what the
    /// window actually renders afterwards.
    #[gpui_kit::test]
    fn root_renders_extract_by_default_and_switches_panels(mut cx: &mut TestAppContext) {
        let (handle, root) = open_root(&mut cx, |_window, cx| {
            cx.new(|_cx| RustDoctor {
                current_view: View::default(),
                collapsed: false,
                extract: None,
                translate: None,
                map: None,
            })
        });

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("extract-start").is_some());
            assert!(window.try_find("translate-start").is_none());
            assert!(window.try_find("map-start").is_none());
        })
        .unwrap();
        assert!(cx.read(|cx| root.read(cx).extract.is_some()));
        assert!(cx.read(|cx| root.read(cx).translate.is_none()));

        cx.update_window(handle, |_, window, cx| {
            root.update(cx, |this, cx| {
                this.current_view = View::Translate;
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.try_find("translate-start").is_some());
            assert!(window.try_find("extract-start").is_none());
        })
        .unwrap();
        assert!(cx.read(|cx| root.read(cx).translate.is_some()));
        assert!(cx.read(|cx| root.read(cx).map.is_none()));
    }
}
