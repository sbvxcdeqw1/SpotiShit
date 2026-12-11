use druid::{
    commands,
    piet::{Text, TextLayout, TextLayoutBuilder},
    widget::{prelude::*, Either, Flex, Scroll, ViewSwitcher},
    Affine, FontFamily, Insets, KbKey, MouseButton, Point, Rect, WidgetExt,
};

use crate::{
    cmd,
    data::{AppState, Nav},
    widget::{icons, icons::SvgIcon, Border, Empty},
};

use super::{lyrics, playlist, theme, user};

pub fn sidebar() -> impl Widget<AppState> {
    ViewSwitcher::new(
        |data: &AppState, _| data.config.navigation_expanded,
        |expanded, _, _| {
            let expanded = *expanded;
            let toggle = Control::new(
                if expanded {
                    "Свернуть меню"
                } else {
                    "Развернуть меню"
                },
                &icons::NAVIGATION,
                expanded,
                |_, data| {
                    data.config.navigation_expanded = !data.config.navigation_expanded;
                    data.config.save();
                },
            );
            let menu = Flex::column().with_child(toggle);
            #[cfg(not(windows))]
            let menu = if expanded {
                menu.with_child(super::search::input_widget().padding(4.0))
            } else {
                menu
            };
            let menu = menu
                .with_spacer(8.0)
                .with_child(route("Главная", &icons::HOME, Nav::Home, expanded))
                .with_spacer(4.0)
                .with_child(route(
                    "Треки",
                    &icons::MUSIC_NOTE,
                    Nav::SavedTracks,
                    expanded,
                ))
                .with_spacer(4.0)
                .with_child(route("Альбомы", &icons::ALBUM, Nav::SavedAlbums, expanded))
                .with_spacer(4.0)
                .with_child(route("Подкасты", &icons::PODCAST, Nav::Shows, expanded))
                .with_spacer(10.0)
                .with_child(
                    Control::new("Spotify DJ", &icons::PLAY, expanded, |ctx, _| {
                        ctx.submit_command(cmd::PLAY_SPOTIFY_DJ.to(cmd::WIDGET_PLAYBACK));
                    })
                    .active(|data| data.spotify_dj_active)
                    .disabled_if(|data, _| data.starting_dj),
                )
                .with_child(Either::new(
                    |data: &AppState, _| data.starting_dj || data.spotify_dj_active,
                    Control::new(
                        "Сменить подборку",
                        &icons::PLAY_SHUFFLE,
                        expanded,
                        |ctx, _| {
                            ctx.submit_command(cmd::CHANGE_SPOTIFY_DJ_MIX.to(cmd::WIDGET_PLAYBACK));
                        },
                    )
                    .disabled_if(|data, _| data.starting_dj || data.changing_dj_mix)
                    .padding((0.0, 4.0, 0.0, 0.0)),
                    Empty,
                ))
                .padding((
                    8.0,
                    if cfg!(target_os = "macos") { 24.0 } else { 6.0 },
                    8.0,
                    4.0,
                ));

            let mut panel = Flex::column().must_fill_main_axis(true).with_child(menu);
            if expanded {
                panel.add_flex_child(
                    Scroll::new(playlist::list_widget())
                        .vertical()
                        .expand_height(),
                    1.0,
                );
                panel.add_child(
                    user::user_widget()
                        .center()
                        .fix_height(56.0)
                        .background(Border::Top.with_color(theme::GREY_500)),
                );
            } else {
                panel.add_flex_spacer(1.0);
                panel.add_child(
                    Control::new(
                        "Настройки",
                        &icons::PREFERENCES,
                        false,
                        |ctx, _| {
                            ctx.submit_command(commands::SHOW_PREFERENCES);
                        },
                    )
                    .padding((0.0, 0.0, 0.0, 8.0)),
                );
            }
            panel
                .fix_width(if expanded { 216.0 } else { 64.0 })
                .background(theme::BACKGROUND_DARK)
                .boxed()
        },
    )
}

fn route(title: &'static str, icon: &SvgIcon, nav: Nav, expanded: bool) -> impl Widget<AppState> {
    let target = nav.clone();
    Control::new(title, icon, expanded, move |ctx, _| {
        ctx.submit_command(cmd::NAVIGATE.with(target.clone()));
    })
    .active(move |data| data.nav == nav)
}

pub fn panel_button() -> impl Widget<AppState> {
    let mut button = Control::new("", &icons::PANEL_EXPAND, false, |ctx, _| {
        ctx.submit_command(cmd::TOGGLE_LYRICS)
    })
    .active(|data| lyrics::sidebar_open(data) || matches!(data.nav, Nav::Lyrics));
    button.active_icon = Some(icons::PANEL_COLLAPSE.scale((20.0, 20.0)));
    button.diameter = 28.0;
    button.disabled_if(|data, _| !lyrics::panel_available(data))
}

type Action = Box<dyn Fn(&mut EventCtx, &mut AppState)>;

struct Control {
    title: &'static str,
    icon: icons::Icon,
    active_icon: Option<icons::Icon>,
    expanded: bool,
    diameter: f64,
    action: Action,
    active: Box<dyn Fn(&AppState) -> bool>,
}

impl Control {
    fn new(
        title: &'static str,
        icon: &SvgIcon,
        expanded: bool,
        action: impl Fn(&mut EventCtx, &mut AppState) + 'static,
    ) -> Self {
        Self {
            title,
            icon: icon
                .scale((20.0, 20.0))
                .with_color(theme::MENU_BUTTON_FG_INACTIVE),
            active_icon: None,
            expanded,
            diameter: 44.0,
            action: Box::new(action),
            active: Box::new(|_| false),
        }
    }

    fn active(mut self, active: impl Fn(&AppState) -> bool + 'static) -> Self {
        self.active = Box::new(active);
        self
    }
}

impl Widget<AppState> for Control {
    fn event(&mut self, ctx: &mut EventCtx, event: &Event, data: &mut AppState, _env: &Env) {
        if ctx.is_disabled() {
            return;
        }
        match event {
            Event::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                ctx.set_active(true);
                ctx.request_paint();
            }
            Event::MouseUp(mouse) if ctx.is_active() && mouse.button == MouseButton::Left => {
                ctx.set_active(false);
                if ctx.is_hot() {
                    (self.action)(ctx, data);
                }
                ctx.request_paint();
            }
            Event::KeyDown(key)
                if ctx.is_focused()
                    && !key.repeat
                    && (key.key == KbKey::Enter
                        || matches!(&key.key, KbKey::Character(value) if value == " ")) =>
            {
                (self.action)(ctx, data);
                ctx.set_handled();
            }
            _ => {}
        }
    }

    fn lifecycle(
        &mut self,
        ctx: &mut LifeCycleCtx,
        event: &LifeCycle,
        _data: &AppState,
        _env: &Env,
    ) {
        match event {
            LifeCycle::BuildFocusChain => ctx.register_for_focus(),
            LifeCycle::HotChanged(_) | LifeCycle::FocusChanged(_) => ctx.request_paint(),
            _ => {}
        }
    }

    fn update(&mut self, ctx: &mut UpdateCtx, _old: &AppState, _data: &AppState, _env: &Env) {
        ctx.request_paint();
    }

    fn layout(
        &mut self,
        ctx: &mut LayoutCtx,
        bc: &BoxConstraints,
        _data: &AppState,
        _env: &Env,
    ) -> Size {
        if !self.expanded && !self.title.is_empty() {
            ctx.set_paint_insets(Insets::new(0.0, 0.0, 185.0, 0.0));
        }
        bc.constrain(Size::new(
            if self.expanded { 196.0 } else { self.diameter },
            self.diameter,
        ))
    }

    fn paint(&mut self, ctx: &mut PaintCtx, data: &AppState, env: &Env) {
        let active = (self.active)(data);
        let hot = ctx.is_hot() && !ctx.is_disabled();
        let center = Point::new(self.diameter / 2.0, self.diameter / 2.0);
        let circle = druid::kurbo::Circle::new(center, center.x - 1.0);
        if active || hot {
            ctx.fill(
                circle,
                &env.get(if active {
                    theme::MENU_BUTTON_BG_ACTIVE
                } else {
                    theme::LINK_HOT_COLOR
                }),
            );
        }
        if ctx.is_focused() {
            ctx.stroke(circle, &env.get(theme::PLAYER_ACCENT), 1.5);
        }
        let foreground = env.get(if ctx.is_disabled() {
            theme::PLACEHOLDER_COLOR
        } else if active {
            theme::MENU_BUTTON_FG_ACTIVE
        } else {
            theme::MENU_BUTTON_FG_INACTIVE
        });
        let icon = match &mut self.active_icon {
            Some(icon) if active => icon,
            _ => &mut self.icon,
        };
        icon.set_color(foreground.clone());
        ctx.with_save(|ctx| {
            ctx.transform(Affine::translate((center.x - 10.0, center.y - 10.0)));
            icon.paint(ctx, data, env);
        });
        if !self.title.is_empty() && (self.expanded || hot || ctx.is_focused()) {
            let Ok(text) = ctx
                .text()
                .new_text_layout(self.title)
                .font(FontFamily::SYSTEM_UI, 13.0)
                .text_color(foreground)
                .build()
            else {
                return;
            };
            let size = text.size();
            let y = center.y - size.height / 2.0;
            if self.expanded {
                ctx.draw_text(&text, Point::new(self.diameter + 4.0, y));
            } else {
                let x = self.diameter + 13.0;
                let background = env.get(theme::GREY_600);
                ctx.paint_with_z_index(100, move |ctx| {
                    let bubble = Rect::from_origin_size(
                        Point::new(x - 8.0, y - 5.0),
                        Size::new(size.width + 16.0, size.height + 10.0),
                    )
                    .to_rounded_rect(6.0);
                    ctx.fill(bubble, &background);
                    ctx.draw_text(&text, Point::new(x, y));
                });
            }
        }
    }
}
