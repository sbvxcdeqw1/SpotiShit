use std::sync::Arc;

use crate::webapi::WebApi;
use druid::{
    widget::{prelude::*, FillStrat, Image},
    Data, ExtEventSink, ImageBuf, Point, Selector, WidgetId, WidgetPod,
};

pub const REQUEST_DATA: Selector<Arc<str>> = Selector::new("remote-image.request-data");
pub const PLAYER_DATA: Selector<Arc<str>> = Selector::new("remote-image.player-data");
pub const NEARBY_DATA: Selector<Arc<str>> = Selector::new("remote-image.nearby-data");
pub const PREFETCH_DATA: Selector<Arc<str>> = Selector::new("remote-image.prefetch-data");
pub const PROVIDE_DATA: Selector<ImagePayload> = Selector::new("remote-image.provide-data");

#[derive(Clone)]
pub struct ImagePayload {
    pub location: Arc<str>,
    pub image_buf: Option<ImageBuf>,
}

pub struct RemoteImage<T> {
    placeholder: WidgetPod<T, Box<dyn Widget<T>>>,
    image: Option<Image>,
    near_rows: bool,
    warmed: bool,
    locator: Box<dyn Fn(&T, &Env) -> Vec<Arc<str>>>,
    locations: Vec<Arc<str>>,
    candidate: usize,
    eager: bool,
    request_target: Option<(ExtEventSink, WidgetId)>,
    requested: bool,
}

impl<T: Data> RemoteImage<T> {
    pub fn new(
        placeholder: impl Widget<T> + 'static,
        locator: impl Fn(&T, &Env) -> Option<Arc<str>> + 'static,
    ) -> Self {
        Self::with_locations(
            placeholder,
            move |data, env| locator(data, env).into_iter().collect(),
            false,
        )
    }

    pub fn with_fallbacks(
        placeholder: impl Widget<T> + 'static,
        locator: impl Fn(&T, &Env) -> Vec<Arc<str>> + 'static,
    ) -> Self {
        Self::with_locations(placeholder, locator, false)
    }

    pub fn warm_nearby_rows(mut self) -> Self {
        self.near_rows = true;
        self
    }

    pub fn load_early(mut self) -> Self {
        self.eager = true;
        self
    }

    fn with_locations(
        placeholder: impl Widget<T> + 'static,
        locator: impl Fn(&T, &Env) -> Vec<Arc<str>> + 'static,
        eager: bool,
    ) -> Self {
        Self {
            placeholder: WidgetPod::new(placeholder).boxed(),
            locator: Box::new(locator),
            locations: Vec::new(),
            candidate: 0,
            eager,
            image: None,
            near_rows: false,
            warmed: false,
            request_target: None,
            requested: false,
        }
    }

    fn set_locations(&mut self, locations: Vec<Arc<str>>) {
        self.candidate = 0;
        self.warmed = false;
        let cached = locations.iter().enumerate().find_map(|(index, location)| {
            WebApi::global()
                .get_cached_image(location)
                .map(|buffer| (index, buffer))
        });
        self.requested = cached.as_ref().is_some_and(|(index, _)| *index == 0);
        self.image = cached.map(|(_, buffer)| Image::new(buffer).fill_mode(FillStrat::Cover));
        self.locations = locations;
    }

    fn request_image(&mut self) {
        if !self.requested {
            if let (Some(location), Some((sink, widget_id))) =
                (self.locations.get(self.candidate), &self.request_target)
            {
                let request = if self.eager {
                    PLAYER_DATA
                } else {
                    REQUEST_DATA
                };
                self.requested = sink
                    .submit_command(request, location.clone(), *widget_id)
                    .is_ok();
            }
        }
    }
}

impl<T: Data> Widget<T> for RemoteImage<T> {
    fn event(&mut self, ctx: &mut EventCtx, event: &Event, data: &mut T, env: &Env) {
        if let Event::Command(cmd) = event {
            if let Some(payload) = cmd.get(PROVIDE_DATA) {
                if Some(&payload.location) == self.locations.get(self.candidate) {
                    if let Some(buffer) = &payload.image_buf {
                        self.image = Some(Image::new(buffer.clone()).fill_mode(FillStrat::Cover));
                        ctx.children_changed();
                        ctx.request_layout();
                        ctx.request_paint();
                    } else if self.image.is_none() {
                        self.candidate += 1;
                        self.requested = false;
                        self.request_image();
                    }
                }
                return;
            }
        }
        if let Some(image) = self.image.as_mut() {
            image.event(ctx, event, data, env);
        } else {
            self.placeholder.event(ctx, event, data, env);
        }
    }

    fn lifecycle(&mut self, ctx: &mut LifeCycleCtx, event: &LifeCycle, data: &T, env: &Env) {
        if let LifeCycle::WidgetAdded = event {
            let locations = (self.locator)(data, env);
            self.set_locations(locations);
            self.request_target = Some((ctx.get_external_handle(), ctx.widget_id()));
            if self.eager {
                self.request_image();
            }
        }
        // Warm a small margin around the viewport without retaining offscreen
        // bitmaps in the widget tree. The delegate limits speculative work.
        if self.near_rows && !self.requested && !self.warmed {
            if let LifeCycle::ViewContextChanged(view) = event {
                if !view.clip.is_empty()
                    && view.clip.y1 >= -240.0
                    && view.clip.y0 <= ctx.size().height + 240.0
                {
                    if let Some(url) = self.locations.first() {
                        self.warmed = true;
                        ctx.submit_command(NEARBY_DATA.with(url.clone()).to(druid::Target::Global));
                    }
                }
            }
        }
        if let Some(image) = self.image.as_mut() {
            image.lifecycle(ctx, event, data, env);
        } else {
            self.placeholder.lifecycle(ctx, event, data, env);
        }
    }

    fn update(&mut self, ctx: &mut UpdateCtx, old_data: &T, data: &T, env: &Env) {
        let locations = (self.locator)(data, env);
        if locations != self.locations {
            self.set_locations(locations);
            if self.eager {
                self.request_image();
            }
            ctx.children_changed();
            ctx.request_layout();
            ctx.request_paint();
            return;
        }
        if let Some(image) = self.image.as_mut() {
            image.update(ctx, old_data, data, env);
        } else {
            self.placeholder.update(ctx, data, env);
        }
    }

    fn layout(&mut self, ctx: &mut LayoutCtx, bc: &BoxConstraints, data: &T, env: &Env) -> Size {
        if let Some(image) = self.image.as_mut() {
            image.layout(ctx, bc, data, env)
        } else {
            let size = self.placeholder.layout(ctx, bc, data, env);
            self.placeholder.set_origin(ctx, Point::ORIGIN);
            size
        }
    }

    fn paint(&mut self, ctx: &mut PaintCtx, data: &T, env: &Env) {
        // WidgetPod skips painting rows outside the visible region of the scroll view.
        // A prefetch can finish between WidgetAdded and the first visible frame.
        // Fixed-size rows can draw the cached bitmap immediately, without a command.
        if self.near_rows && self.image.is_none() {
            if let Some(buffer) = self
                .locations
                .get(self.candidate)
                .and_then(|url| WebApi::global().get_cached_image(url))
            {
                self.image = Some(Image::new(buffer).fill_mode(FillStrat::Cover));
                self.requested = true;
            }
        }
        self.request_image();

        if let Some(image) = self.image.as_mut() {
            ctx.with_save(|ctx| image.paint(ctx, data, env))
        } else {
            self.placeholder.paint(ctx, data, env)
        }
    }
}
