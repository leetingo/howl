//! The iOS entry: the device's video, whose pictures show in the display
//! layer of one native view for each screen, the watch's and the
//! preview's, which each mount of that screen takes along; UIKit's
//! switch, which only draws; the glass of a key, which reacts to the
//! finger; the system menu of a menu key; and the screen kept on.

#[allow(unsafe_code)]
mod menu;

use std::cell::OnceCell;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use howl_ui::core::Video;
use howl_ui::media::{DeviceVideo, Screen, Shows, screen_view};
use nsh_core::JsonValue;
use nsh_core::prelude::native_components;
use nsh_platform_ios::{ComponentContext, Components, NativeComponent};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_foundation::NSString;
use objc2_ui_kit::{
    UIApplication, UIColor, UICornerConfiguration, UIGlassEffect, UIGlassEffectStyle, UIImage,
    UIImageRenderingMode, UIImageSymbolConfiguration, UIImageSymbolWeight, UIImageView, UISwitch,
    UIView, UIViewAutoresizing, UIViewContentMode, UIVisualEffectView,
};

use crate::{GLASS_VIEW, MENU_VIEW, REWIND, SCREEN_KEPT_ON, SWITCH_VIEW};

thread_local! {
    /// The one view of each screen, by `Shows`: picture in picture needs
    /// the watch's layer. The decoders feed them from threads of their
    /// own.
    static SCREENS: OnceCell<[Screen; 2]> = const { OnceCell::new() };
}

/// The device's video, made with the screen it shows on.
static VIDEO: OnceLock<Arc<DeviceVideo>> = OnceLock::new();

/// The device's video. NSH registers the components, and so makes the
/// screen, when it makes the app's view, before the app starts.
pub fn video() -> Option<Arc<dyn Video>> {
    VIDEO.get().map(|video| video.clone() as Arc<dyn Video>)
}

#[native_components(ios)]
fn components(components: &Components) {
    let mtm = MainThreadMarker::new().expect("components register on the main thread");
    SCREENS.with(|screens| {
        screens.get_or_init(|| {
            // Only the watch goes on in picture in picture: the preview
            // of a share of this screen would show itself.
            let screens = Shows::ALL.map(|shows| match shows {
                Shows::Watch => Screen::with_pip(mtm),
                Shows::Preview => Screen::new(mtm),
            });
            let size = UIViewAutoresizing::FlexibleWidth | UIViewAutoresizing::FlexibleHeight;
            for screen in &screens {
                screen.view().setAutoresizingMask(size);
            }
            let (shown, cleared) = (
                screens.each_ref().map(Screen::feed),
                screens.each_ref().map(Screen::feed),
            );
            let video = DeviceVideo::new(
                move |shows, picture| shown[shows as usize].show(&picture),
                move |shows| cleared[shows as usize].clear(),
            );
            let _ = VIDEO.set(Arc::new(video.rewinding(REWIND)));
            screens
        });
    });
    for shows in Shows::ALL {
        components.register(
            screen_view(shows),
            // Each mount gets a place of its own, and the newest takes the
            // screen: NSH may unmount the old place after the new one
            // mounted, and its removal then takes only the empty place
            // along.
            Rc::new(move |_| {
                let place = UIView::new(mtm);
                let view = SCREENS.with(|s| s.get().map(|s| s[shows as usize].view()));
                let view = view.expect("the screens are made before they mount");
                view.setFrame(place.bounds());
                place.addSubview(&view);
                Box::new(Shown(place))
            }),
        );
    }
    components.register(
        SWITCH_VIEW,
        Rc::new(move |cx: ComponentContext| {
            let switch = UISwitch::new(mtm);
            // The view around it takes the presses, VoiceOver's too.
            switch.setUserInteractionEnabled(false);
            switch.sizeToFit();
            let size = switch.frame().size;
            cx.set_size(size.width as f32, size.height as f32);
            Box::new(Switch {
                switch,
                drawn: false,
            })
        }),
    );
    components.register(
        MENU_VIEW,
        Rc::new(move |cx| Box::new(menu::Menu::new(cx, mtm))),
    );
    components.register(
        SCREEN_KEPT_ON,
        Rc::new(move |_| {
            let view = UIView::new(mtm);
            UIApplication::sharedApplication(mtm).setIdleTimerDisabled(true);
            Box::new(ScreenKeptOn(view))
        }),
    );
    components.register(
        GLASS_VIEW,
        Rc::new(move |_| {
            let glass = UIGlassEffect::effectWithStyle(UIGlassEffectStyle::Regular, mtm);
            glass.setInteractive(true);
            let view =
                UIVisualEffectView::initWithEffect(UIVisualEffectView::alloc(mtm), Some(&glass));
            view.setCornerConfiguration(&UICornerConfiguration::capsuleConfiguration());
            let symbol = UIImageView::new(mtm);
            symbol.setContentMode(UIViewContentMode::Center);
            symbol.setAutoresizingMask(
                UIViewAutoresizing::FlexibleWidth | UIViewAutoresizing::FlexibleHeight,
            );
            symbol.setFrame(view.contentView().bounds());
            view.contentView().addSubview(&symbol);
            Box::new(Glass {
                view,
                symbol,
                name: String::new(),
                size: 0.0,
                tint: None,
            })
        }),
    );
}

/// An RGBA color prop, each part 0 to 1.
fn color(value: &JsonValue) -> Option<Retained<UIColor>> {
    let JsonValue::Array(rgba) = value else {
        return None;
    };
    let part = |i: usize| rgba.get(i).and_then(JsonValue::as_f64).unwrap_or(1.0);
    Some(UIColor::colorWithRed_green_blue_alpha(
        part(0),
        part(1),
        part(2),
        part(3),
    ))
}

/// Interactive Liquid Glass, as UIKit's glass buttons have: it swells and
/// shimmers under the finger, stays lifted while the finger drags, and its
/// symbol moves with it. It is no control, so the view around it still
/// takes the press.
struct Glass {
    view: Retained<UIVisualEffectView>,
    symbol: Retained<UIImageView>,
    name: String,
    size: f64,
    tint: Option<Retained<UIColor>>,
}

impl Glass {
    fn show(&self) {
        let config = UIImageSymbolConfiguration::configurationWithPointSize_weight(
            self.size,
            UIImageSymbolWeight::Medium,
        );
        let image = UIImage::systemImageNamed_withConfiguration(
            &NSString::from_str(&self.name),
            Some(&config),
        );
        let image = match (image, &self.tint) {
            // Drawn in its own color: a template takes the system's tint.
            (Some(image), Some(tint)) => Some(
                image.imageWithTintColor_renderingMode(tint, UIImageRenderingMode::AlwaysOriginal),
            ),
            (image, _) => image,
        };
        self.symbol.setImage(image.as_deref());
    }
}

impl NativeComponent for Glass {
    fn view(&self) -> &UIView {
        &self.view
    }

    fn set_prop(&mut self, name: &str, value: Option<&JsonValue>) {
        match (name, value) {
            ("symbol", Some(v)) => self.name = v.as_str().unwrap_or_default().to_owned(),
            ("size", Some(v)) => self.size = v.as_f64().unwrap_or_default(),
            ("tint", Some(v)) => self.tint = color(v),
            // The symbol alone, on glass another view draws.
            ("bare", Some(_)) => self.view.setEffect(None),
            _ => return,
        }
        self.show();
    }
}

/// UIKit's switch; it slides to each new value once it has shown one.
struct Switch {
    switch: Retained<UISwitch>,
    drawn: bool,
}

impl NativeComponent for Switch {
    fn view(&self) -> &UIView {
        &self.switch
    }

    fn set_prop(&mut self, name: &str, value: Option<&JsonValue>) {
        match (name, value) {
            ("on", Some(on)) => {
                let on = on.as_bool().unwrap_or(false);
                self.switch.setOn_animated(on, self.drawn);
                self.drawn = true;
            }
            ("tint", Some(tint)) => {
                if let Some(tint) = color(tint) {
                    self.switch.setOnTintColor(Some(&tint));
                }
            }
            _ => {}
        }
    }
}

/// The screen kept on while it is mounted. The app mounts one at a time.
struct ScreenKeptOn(Retained<UIView>);

impl NativeComponent for ScreenKeptOn {
    fn view(&self) -> &UIView {
        &self.0
    }

    fn set_prop(&mut self, _: &str, _: Option<&JsonValue>) {}
}

impl Drop for ScreenKeptOn {
    fn drop(&mut self) {
        UIApplication::sharedApplication(self.0.mtm()).setIdleTimerDisabled(false);
    }
}

/// The place of the screen's view, as NSH lays it out.
struct Shown(Retained<UIView>);

impl NativeComponent for Shown {
    fn view(&self) -> &UIView {
        &self.0
    }

    fn set_prop(&mut self, _: &str, _: Option<&JsonValue>) {}
}
