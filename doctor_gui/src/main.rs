mod assets;
mod extract_view;
mod jobs;
mod map_view;
mod translate_view;
mod widgets;

use gpui_kit::{
    AppContext as _, Bounds, Context, Entity, IntoElement, ParentElement as _, Render, Size, Styled as _, Window, WindowBounds, WindowOptions, assets::IconName, base::{h_flex, v_flex}, component::{scroll::ScrollableElement, sidebar::{Sidebar, SidebarMenu, SidebarMenuItem, SidebarToggleButton}}, px,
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
                let panel =
                    self.extract
                        .get_or_insert_with(|| cx.new(|cx| ExtractView::new(win, cx)));
                v_flex()
                    .size_full()
                    .overflow_y_scrollbar()
                    .child(panel.clone())
            }
            View::Translate => {
                let panel = self.translate.get_or_insert_with(|| {
                    cx.new(|cx| TranslateView::new(win, cx))
                });
                v_flex()
                    .size_full()
                    .overflow_y_scrollbar()
                    .child(panel.clone())
            }
            View::Map => {
                let panel = self.map.get_or_insert_with(|| cx.new(|cx| MapView::new(win, cx)));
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
