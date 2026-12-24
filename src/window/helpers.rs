use super::*;

thread_local!(static NARROW: Cell<bool> = const { Cell::new(false) });

/// The window is so narrow that the side bar is folded away.
pub(super) fn narrow() -> bool {
    NARROW.get()
}

/// True when that is new.
pub(super) fn set_narrow(narrow: bool) -> bool {
    NARROW.replace(narrow) != narrow
}

pub(super) fn label(text: &str, style: &str) -> gtk::Label {
    let l = gtk::Label::builder().label(text).xalign(0.).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).natural_wrap_mode(gtk::NaturalWrapMode::None).build();
    if !style.is_empty() {
        l.add_css_class(style);
    }
    l
}

pub(super) fn column(spacing: i32) -> gtk::Box {
    gtk::Box::new(Vertical, spacing)
}

pub(super) fn card() -> gtk::Box {
    let group = column(8);
    group.add_css_class("panel");
    group
}

pub(super) fn clear(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

pub(super) fn named(widget: &impl IsA<gtk::Accessible>, name: &str) {
    widget.update_property(&[gtk::accessible::Property::Label(name)]);
}

pub(super) fn icon_button(icon: &str, name: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    named(&button, name);
    button.set_tooltip_text(Some(name));
    button.add_css_class("bare");
    button.set_valign(gtk::Align::Center);
    button
}

pub(super) fn button(text: &str) -> gtk::Button {
    let b = gtk::Button::new();
    let caption = label(text, "");
    caption.set_xalign(0.5);
    b.set_child(Some(&caption));
    b.add_css_class("soft");
    named(&b, text);
    b
}

/// Text with its first `n` bytes in bold. Never markup, because it can come from a model.
pub(super) fn bold_start(text: &str, n: usize) -> gtk::Label {
    let l = label(text, "");
    let attributes = gtk::pango::AttrList::new();
    let mut bold = gtk::pango::AttrInt::new_weight(gtk::pango::Weight::Bold);
    bold.set_end_index(n as u32);
    attributes.insert(bold);
    l.set_attributes(Some(&attributes));
    l
}

/// Text that can be pressed, with a small icon before it.
pub(super) fn icon_link(icon: &str, text: &str, name: &str) -> gtk::Button {
    let b = link("", name);
    let face = gtk::Box::new(Horizontal, 6);
    let image = gtk::Image::from_icon_name(icon);
    image.set_pixel_size(15);
    face.append(&image);
    let words = label(text, "");
    words.set_wrap(false);
    words.set_ellipsize(gtk::pango::EllipsizeMode::End);
    face.append(&words);
    b.set_child(Some(&face));
    b
}

/// Text that can be pressed.
pub(super) fn link(text: &str, name: &str) -> gtk::Button {
    let b = gtk::Button::with_label(text);
    b.add_css_class("flat");
    b.add_css_class("link-text");
    b.set_valign(gtk::Align::Center);
    named(&b, name);
    b
}

pub(super) fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).child(child).build()
}

pub(super) fn clamp(child: &impl IsA<gtk::Widget>) -> adw::Clamp {
    adw::Clamp::builder().maximum_size(780).tightening_threshold(780).child(child).build()
}

/// Off when the owner asked for less movement.
pub(super) fn animated() -> bool {
    gtk::Settings::default().is_none_or(|s| s.is_gtk_enable_animations())
}

/// Calls `f` with values on the way. Without animations only with the last one.
pub(super) fn animate(widget: &impl IsA<gtk::Widget>, (from, to): (f64, f64), ms: u32, f: impl Fn(f64) + 'static) -> adw::TimedAnimation {
    let moves = adw::TimedAnimation::builder()
        .widget(widget)
        .value_from(from)
        .value_to(to)
        .duration(ms)
        .easing(adw::Easing::EaseOutCubic)
        .target(&adw::CallbackAnimationTarget::new(f))
        .build();
    moves.play();
    moves
}

pub(super) fn pending(item: &Item) -> bool {
    item.status == Status::Available || item.stage == Stage::Space
}

pub(super) fn selectable(item: &Item) -> bool {
    item.status == Status::Available
        && item.target.is_some()
        && item.in_use.is_empty()
        && item.actions.contains(&Action::Update)
        && item.advice != Advice::FixFirst
}

pub(super) fn outcome(result: &Outcome) -> String {
    match result {
        Outcome::Done => "Done.".into(),
        Outcome::Failed(reason) => {
            format!("Failed. {reason} We could not confirm whether it still works.")
        }
        Outcome::RolledBack(reason) => format!("It did not work, so the old version is back and works. {reason}"),
        Outcome::Skipped(reason) => reason.clone(),
        Outcome::Running => "In progress.".into(),
        Outcome::Unknown => "The result is unknown. Check before trying again.".into(),
    }
}

/// Looks and sounds switched off, but still hears a press, which has to check for itself. GTK loses the first press on
/// a button that was insensitive while the mouse already rested on it.
pub(super) fn ready(b: &gtk::Button, on: bool) {
    if on { b.remove_css_class("off") } else { b.add_css_class("off") }
    b.update_state(&[gtk::accessible::State::Disabled(!on)]);
}

/// Hears keys before the widget itself does. `f` says whether the key ends there.
pub(super) fn on_keys(widget: &impl IsA<gtk::Widget>, f: impl Fn(gdk::Key, gdk::ModifierType) -> bool + 'static) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed(move |_, key, _, mods| f(key, mods).into());
    widget.add_controller(keys);
}

/// Words that are cut rather than wrapped.
pub(super) fn one_line(text: &str, class: &str) -> gtk::Label {
    let l = label(text, class);
    l.set_wrap(false);
    l.set_ellipsize(gtk::pango::EllipsizeMode::End);
    l
}

#[cfg(test)]
mod tests {
    use super::*;

    fn demo() -> Scan {
        serde_json::from_str(include_str!("../../tests/fixtures/demo.json")).unwrap()
    }

    #[test]
    fn only_what_can_be_installed_can_be_ticked() {
        let scan = demo();
        for stage in Stage::ALL {
            assert!(scan.items.iter().any(|i| i.stage == stage && pending(i)));
        }
        let mut item = scan.items.into_iter().find(|i| selectable(i) && i.advice == Advice::Update).unwrap();
        item.in_use.push("Editor".into());
        assert!(!selectable(&item));
        item.in_use.clear();
        item.advice = Advice::Wait;
        assert!(selectable(&item));
        item.status = Status::Held;
        assert!(!selectable(&item));
    }

    #[test]
    fn only_verified_recovery_claims_success() {
        for result in [
            Outcome::Failed(String::new()),
            Outcome::Skipped(String::new()),
            Outcome::Unknown,
        ] {
            assert!(!outcome(&result).contains("old version is back"));
        }
        assert!(outcome(&Outcome::RolledBack(String::new())).contains("old version is back"));
    }
}
