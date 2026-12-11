//! The system menu of a menu key (`parts::menu_key`) on iOS: a
//! transparent `UIButton` over the key that opens its `UIMenu` when the
//! finger lifts.
//!
//! UIKit opens a button's menu on touch-down (`showsMenuAsPrimaryAction`).
//! This button holds no menu while it is closed, so a touch-down opens
//! nothing and the button acts as a plain one. Its primary action (the
//! finger lifting inside it, or VoiceOver's activation) gives it the menu
//! of the current items and opens it with `performPrimaryAction`. The menu
//! goes again once it closed, so the next touch-down opens nothing.

use std::cell::{Cell, RefCell};
use std::ptr::NonNull;

use block2::RcBlock;
use nsh_core::JsonValue;
use nsh_platform_ios::{ComponentContext, NativeComponent};
use objc2::rc::{Retained, Weak};
use objc2::runtime::ProtocolObject;
use objc2::{
    ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel,
};
use objc2_core_foundation::CGFloat;
use objc2_foundation::{NSArray, NSObject, NSString};
use objc2_ui_kit::{
    UIAction, UIBezierPath, UIButton, UIColor, UIContextMenuConfiguration,
    UIContextMenuConfigurationElementOrder, UIContextMenuInteraction,
    UIContextMenuInteractionAnimating, UIControl, UIControlEvents, UIImage, UIMenu, UIMenuElement,
    UIMenuElementAttributes, UIMenuElementState, UIMenuOptions, UIPreviewParameters, UIResponder,
    UITargetedPreview, UIView, UIWindow,
};

/// One item as `parts::menu_key` sends it: an action, or with `items` a
/// submenu or (`inline`) a section.
#[derive(Debug, Default)]
struct Entry {
    id: String,
    label: String,
    icon: String,
    checked: Option<bool>,
    disabled: bool,
    destructive: bool,
    items: Vec<Entry>,
    inline: bool,
    single: bool,
}

fn parse(items: Option<&JsonValue>) -> Vec<Entry> {
    let items = items.and_then(JsonValue::as_array).map_or(&[][..], |v| v);
    (items.iter().filter_map(JsonValue::as_object))
        .map(|item| {
            let string = |k: &str| item.get(k).and_then(JsonValue::as_str).unwrap_or_default();
            let flag = |k: &str| item.get(k).and_then(JsonValue::as_bool).unwrap_or(false);
            Entry {
                id: string("id").to_owned(),
                label: string("label").to_owned(),
                icon: string("icon").to_owned(),
                checked: item.get("checked").and_then(JsonValue::as_bool),
                disabled: flag("disabled"),
                destructive: flag("destructive"),
                items: parse(item.get("items")),
                inline: flag("inline"),
                single: flag("singleSelection"),
            }
        })
        .collect()
}

/// The menu's elements; a chosen action emits `select` with its id.
fn elements(
    entries: &[Entry],
    context: &ComponentContext,
    mtm: MainThreadMarker,
) -> Retained<NSArray<UIMenuElement>> {
    let made: Vec<Retained<UIMenuElement>> = (entries.iter())
        .map(|entry| {
            let image = (!entry.icon.is_empty())
                .then(|| UIImage::systemImageNamed(&NSString::from_str(&entry.icon)))
                .flatten();
            let label = NSString::from_str(&entry.label);
            if entry.items.is_empty() {
                let (id, context) = (entry.id.clone(), context.clone());
                let handler = RcBlock::new(move |_: NonNull<UIAction>| {
                    context.emit("select", JsonValue::from(id.as_str()));
                });
                // SAFETY: UIKit copies the block and runs it on the main
                // thread once the menu closes with this action.
                let action = unsafe {
                    UIAction::actionWithTitle_image_identifier_handler(
                        &label,
                        image.as_deref(),
                        None,
                        RcBlock::as_ptr(&handler),
                        mtm,
                    )
                };
                let mut attributes = UIMenuElementAttributes::empty();
                if entry.disabled {
                    attributes |= UIMenuElementAttributes::Disabled;
                }
                if entry.destructive {
                    attributes |= UIMenuElementAttributes::Destructive;
                }
                action.setAttributes(attributes);
                if let Some(checked) = entry.checked {
                    action.setState(if checked {
                        UIMenuElementState::On
                    } else {
                        UIMenuElementState::Off
                    });
                }
                Retained::into_super(action)
            } else {
                let mut options = UIMenuOptions::empty();
                if entry.inline {
                    options |= UIMenuOptions::DisplayInline;
                }
                if entry.single {
                    options |= UIMenuOptions::SingleSelection;
                }
                let children = elements(&entry.items, context, mtm);
                Retained::into_super(UIMenu::menuWithTitle_image_identifier_options_children(
                    &label,
                    image.as_deref(),
                    None,
                    options,
                    &children,
                    mtm,
                ))
            }
        })
        .collect();
    NSArray::from_retained_slice(&made)
}

struct Ivars {
    entries: RefCell<Vec<Entry>>,
    title: RefCell<String>,
    /// While true, the primary action is the one `performPrimaryAction`
    /// sends, not the user's.
    opening: Cell<bool>,
    context: ComponentContext,
}

define_class!(
    /// The transparent button over a menu key: inside the key it is all
    /// VoiceOver reaches.
    #[unsafe(super(UIButton, UIControl, UIView, UIResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct MenuKey;

    impl MenuKey {
        #[unsafe(method(didMoveToWindow))]
        fn did_move_to_window(&self) {
            // SAFETY: calling the superclass implementation.
            let () = unsafe { msg_send![super(self), didMoveToWindow] };
            if self.window().is_some()
                && let Some(key) = self.key()
            {
                let me: &UIView = self;
                let only = NSArray::<UIView>::from_slice(&[me]);
                // SAFETY: UIAccessibilityContainer's NSArray property,
                // which every NSObject has.
                let () = unsafe { msg_send![&*key, setAccessibilityElements: &*only] };
            }
        }

        // The key would keep the button alive, and VoiceOver would reach
        // a button no longer there. Only clear if the key still lists
        // this button alone, in case a replacement button already claimed it.
        #[unsafe(method(willMoveToWindow:))]
        fn will_move_to_window(&self, window: Option<&UIWindow>) {
            if window.is_none()
                && let Some(key) = self.key()
            {
                // SAFETY: UIAccessibilityContainer's NSArray property, which
                // every NSObject has.
                let listed: Option<Retained<NSArray<NSObject>>> =
                    unsafe { msg_send![&*key, accessibilityElements] };
                let listed: Vec<*const NSObject> = listed
                    .map(|a| a.iter().map(|o| Retained::as_ptr(&o)).collect())
                    .unwrap_or_default();
                let me: &NSObject = self;
                if lists_only(&listed, me) {
                    let none: Option<&NSArray<NSObject>> = None;
                    // SAFETY: as above; nil is the property's default.
                    let () = unsafe { msg_send![&*key, setAccessibilityElements: none] };
                }
            }
            // SAFETY: calling the superclass implementation.
            let () = unsafe { msg_send![super(self), willMoveToWindow: window] };
        }

        // The menu grows out of the key the app drew: UIKit hides the
        // view it morphs from while the menu is up, and the transparent
        // button would leave the key showing through the menu's glass.
        #[unsafe(method_id(contextMenuInteraction:previewForHighlightingMenuWithConfiguration:))]
        fn highlighting_preview(
            &self,
            _interaction: &UIContextMenuInteraction,
            _configuration: &UIContextMenuConfiguration,
        ) -> Option<Retained<UITargetedPreview>> {
            self.preview()
        }

        #[unsafe(method_id(contextMenuInteraction:previewForDismissingMenuWithConfiguration:))]
        fn dismissing_preview(
            &self,
            _interaction: &UIContextMenuInteraction,
            _configuration: &UIContextMenuConfiguration,
        ) -> Option<Retained<UITargetedPreview>> {
            self.preview()
        }

        #[unsafe(method(contextMenuInteraction:willEndForConfiguration:animator:))]
        fn will_end(
            &self,
            interaction: &UIContextMenuInteraction,
            configuration: &UIContextMenuConfiguration,
            animator: Option<&ProtocolObject<dyn UIContextMenuInteractionAnimating>>,
        ) {
            // SAFETY: asking UIButton whether it answers the selector, and
            // calling its implementation only then.
            let inherited: bool = unsafe {
                msg_send![
                    UIButton::class(),
                    instancesRespondToSelector: sel!(contextMenuInteraction:willEndForConfiguration:animator:)
                ]
            };
            if inherited {
                // SAFETY: calling the superclass implementation.
                let () = unsafe {
                    msg_send![
                        super(self),
                        contextMenuInteraction: interaction,
                        willEndForConfiguration: configuration,
                        animator: animator
                    ]
                };
            }
            if !releases() {
                return;
            }
            let me = Weak::from_retained(&self.retain());
            let drop_menu = RcBlock::new(move || {
                if let Some(me) = me.load() {
                    me.setMenu(None);
                }
            });
            match animator {
                Some(animator) => animator.addCompletion(&drop_menu),
                None => drop_menu.call(()),
            }
        }
    }
);

impl MenuKey {
    fn new(context: ComponentContext, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            entries: RefCell::default(),
            title: RefCell::default(),
            opening: Cell::new(false),
            context,
        });
        // SAFETY: UIButton's designated initializer; `init` makes a
        // custom button, as `buttonWithType:` does.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.setShowsMenuAsPrimaryAction(true);
        // The items read from the top down wherever the key is, as on
        // Android: UIKit would put the first item next to a key low on the
        // screen.
        this.setPreferredMenuElementOrder(UIContextMenuConfigurationElementOrder::Fixed);
        let me = Weak::from_retained(&this);
        let open = RcBlock::new(move |_: NonNull<UIAction>| {
            if let Some(me) = me.load() {
                me.open();
            }
        });
        // SAFETY: UIKit copies the block and runs it on the main thread.
        let action = unsafe { UIAction::actionWithHandler(RcBlock::as_ptr(&open), mtm) };
        this.addAction_forControlEvents(&action, UIControlEvents::PrimaryActionTriggered);
        this
    }

    /// Gives the button the menu of the current items and opens it.
    fn open(&self) {
        let ivars = self.ivars();
        if ivars.opening.get() || !releases() {
            return;
        }
        self.set_menu();
        ivars.opening.set(true);
        self.performPrimaryAction();
        ivars.opening.set(false);
    }

    /// Gives the button the menu of the current items: none without any.
    fn set_menu(&self) {
        let ivars = self.ivars();
        let entries = ivars.entries.borrow();
        let menu = (!entries.is_empty()).then(|| {
            let mtm = self.mtm();
            let children = elements(&entries, &ivars.context, mtm);
            let title = NSString::from_str(&ivars.title.borrow());
            UIMenu::menuWithTitle_children(&title, &children, mtm)
        });
        self.setMenu(menu.as_deref());
    }

    /// The key the app drew: the element around the button's container.
    fn key(&self) -> Option<Retained<UIView>> {
        self.superview()?.superview()
    }

    /// The key as the menu's preview, clipped to its rounded outline, on
    /// no platter.
    fn preview(&self) -> Option<Retained<UITargetedPreview>> {
        let key = self.key()?;
        key.window()?;
        let mtm = self.mtm();
        // SAFETY: CALayer's CGFloat property, read on the main thread.
        let radius: CGFloat = unsafe { msg_send![&*key.layer(), cornerRadius] };
        let parameters = UIPreviewParameters::new(mtm);
        parameters.setBackgroundColor(Some(&UIColor::clearColor()));
        parameters.setVisiblePath(Some(&UIBezierPath::bezierPathWithRoundedRect_cornerRadius(
            key.bounds(),
            radius,
        )));
        Some(UITargetedPreview::initWithView_parameters(
            UITargetedPreview::alloc(mtm),
            &key,
            &parameters,
        ))
    }
}

/// Whether UIKit can open a button's menu from code: iOS 17.4 and later.
fn releases() -> bool {
    // SAFETY: NSObject's class method, asked of UIControl.
    unsafe {
        msg_send![
            UIControl::class(),
            instancesRespondToSelector: sel!(performPrimaryAction)
        ]
    }
}

/// The component `MENU_VIEW` names.
pub struct Menu(Retained<MenuKey>);

impl Menu {
    pub fn new(context: ComponentContext, mtm: MainThreadMarker) -> Self {
        Menu(MenuKey::new(context, mtm))
    }
}

impl NativeComponent for Menu {
    fn view(&self) -> &UIView {
        &self.0
    }

    fn set_prop(&mut self, name: &str, value: Option<&JsonValue>) {
        let ivars = self.0.ivars();
        let text = || value.and_then(JsonValue::as_str).map(NSString::from_str);
        match name {
            "items" => {
                *ivars.entries.borrow_mut() = parse(value);
                // Without `performPrimaryAction` the button keeps its menu
                // and UIKit opens it on touch-down.
                if !releases() {
                    self.0.set_menu();
                }
            }
            "title" => {
                *ivars.title.borrow_mut() = text().map(|t| t.to_string()).unwrap_or_default();
                if !releases() {
                    self.0.set_menu();
                }
            }
            "disabled" => self
                .0
                .setEnabled(!value.and_then(JsonValue::as_bool).unwrap_or(false)),
            // SAFETY: UIAccessibility's NSString properties, which every
            // NSObject has; nil clears them.
            "accessibilityLabel" => {
                let () = unsafe { msg_send![&*self.0, setAccessibilityLabel: text().as_deref()] };
            }
            "accessibilityHint" => {
                let () = unsafe { msg_send![&*self.0, setAccessibilityHint: text().as_deref()] };
            }
            _ => {}
        }
    }
}

fn lists_only<T>(listed: &[*const T], me: *const T) -> bool {
    listed.len() == 1 && std::ptr::eq(listed[0], me)
}

#[cfg(test)]
mod tests {
    use super::lists_only;

    #[test]
    fn only_the_buttons_own_list_is_cleared_on_removal() {
        let (me, other) = (1u8, 2u8);
        let (me, other) = (&me as *const u8, &other as *const u8);
        assert!(lists_only(&[me], me));
        assert!(!lists_only(&[], me));
        assert!(!lists_only(&[other], me));
        assert!(!lists_only(&[me, other], me));
    }
}
