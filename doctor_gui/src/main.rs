mod assets;

use gpui_kit::{
    Bounds, Size, Window, WindowBounds, WindowOptions,
    assets::IconName,
    base::{h_flex, v_flex},
    component::sidebar::{Sidebar, SidebarMenu, SidebarMenuItem, SidebarToggleButton},
    prelude::*,
    px,  
};

use crate::assets::AppAssets;

#[derive(Default)]
enum View {
    #[default]
    Extract,
    Translate,
    Map,
}

#[derive(Default)]
struct RustDoctor {
    current_view: View,
    collapsed: bool,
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
                    ),
            )
    }

    fn render_view(&mut self, win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.current_view {
            View::Extract => "extract view",
            View::Translate => "translate view",
            View::Map => "map view",
        }
    }
}

impl Render for RustDoctor {
    fn render(&mut self, win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .size_full()
            .child(self.render_sidebar(win, cx))
            .child(v_flex().child(self.render_view(win, cx)))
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
                    width: px(800.),
                    height: px(600.),
                },
                app,
            ))),
            ..Default::default()
        };
        app.open_window(win_opt, |win, app| app.new(|ctx| RustDoctor::default()))
            .unwrap();
    });
}
