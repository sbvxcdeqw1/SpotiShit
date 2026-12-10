use std::sync::Arc;

use druid::{
    commands,
    widget::{Button, Controller, CrossAxisAlignment, Flex, Label, LineBreaking},
    Command, Env, Event, EventCtx, KbKey, Selector, Size, Widget, WidgetExt, WindowDesc,
    WindowHandle, WindowId, WindowLevel,
};

use crate::{
    data::{AppState, PlaylistRemoveTrack, Track},
    widget::ThemeScope,
};

use super::{library, playlist, theme};

pub const ASK: Selector<TrackRemoval> = Selector::new("app.confirm-track-removal");
const DECIDE: Selector<bool> = Selector::new("track-removal.decide");

#[derive(Clone)]
pub enum TrackRemoval {
    Library(Arc<Track>),
    Playlist {
        name: Arc<str>,
        request: PlaylistRemoveTrack,
    },
}

pub fn window(
    removal: &TrackRemoval,
    parent: WindowId,
    handle: WindowHandle,
) -> WindowDesc<AppState> {
    let (name, from, action) = match removal {
        TrackRemoval::Library(track) => (
            track.name.as_ref(),
            "Любимые треки",
            library::UNSAVE_TRACK.with(track.id),
        ),
        TrackRemoval::Playlist { name, request } => (
            name.as_ref(),
            request.link.name.as_ref(),
            playlist::REMOVE_TRACK.with(request.clone()),
        ),
    };
    let message = Label::new(format!("Удалить «{name}» из «{from}»?"))
        .with_font(theme::UI_FONT_MEDIUM)
        .with_text_size(16.0)
        .with_line_break_mode(LineBreaking::WordWrap)
        .expand_width();
    let buttons = Flex::row()
        .with_flex_spacer(1.0)
        .with_child(
            Button::new("Отмена").on_click(|ctx, _, _| ctx.submit_command(DECIDE.with(false))),
        )
        .with_spacer(10.0)
        .with_child(
            Button::new("Удалить").on_click(|ctx, _, _| ctx.submit_command(DECIDE.with(true))),
        );
    let dialog = Flex::column()
        .cross_axis_alignment(CrossAxisAlignment::Start)
        .with_child(message)
        .with_spacer(12.0)
        .with_child(
            Label::new("Enter — удалить, Esc — отменить").with_text_color(theme::PLACEHOLDER_COLOR),
        )
        .with_flex_spacer(1.0)
        .with_child(buttons)
        .padding(20.0)
        .background(theme::BACKGROUND_DARK)
        .controller(ConfirmRemoval {
            action: Some(action.to(parent)),
        });
    let size = Size::new(460.0, 192.0);
    let parent_size = handle.get_size();
    let position = druid::Point::new(
        (parent_size.width - size.width).max(0.0) / 2.0,
        (parent_size.height - size.height).max(0.0) / 2.0,
    );
    WindowDesc::new(ThemeScope::new(dialog))
        .title("Удаление трека")
        .window_size(size)
        .resizable(false)
        .set_level(WindowLevel::Modal(handle))
        .set_position(position)
}

struct ConfirmRemoval {
    action: Option<Command>,
}

impl<W: Widget<AppState>> Controller<AppState, W> for ConfirmRemoval {
    fn event(
        &mut self,
        child: &mut W,
        ctx: &mut EventCtx,
        event: &Event,
        data: &mut AppState,
        env: &Env,
    ) {
        let answer = match event {
            Event::WindowConnected => {
                ctx.request_focus();
                None
            }
            Event::KeyDown(key) if key.key == KbKey::Enter && !key.repeat => Some(true),
            Event::KeyDown(key) if key.key == KbKey::Escape => Some(false),
            Event::Command(cmd) => cmd.get(DECIDE).copied(),
            _ => None,
        };
        if let Some(confirmed) = answer {
            if let Some(action) = self.action.take() {
                if confirmed {
                    ctx.submit_command(action);
                }
                ctx.submit_command(commands::CLOSE_WINDOW.to(ctx.window_id()));
            }
            ctx.set_handled();
        } else {
            child.event(ctx, event, data, env);
        }
    }
}
