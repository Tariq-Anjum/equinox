//! One row for every list: picture, name, one sentence, versions, and one round control at the end.
use super::{canvas::Canvas, helpers::*, *};
use adw::gtk::{cairo, graphene};
use std::f64::consts::{PI, TAU};

pub(super) struct Row {
    pub root: gtk::Overlay,
    /// Opens the item.
    pub open: gtk::Button,
    pub names: gtk::Box,
    lead: gtk::Label,
    line: gtk::Label,
    bar: gtk::Box,
    old: gtk::Label,
    new: gtk::Label,
    extra: adw::Bin,
    end: adw::Bin,
    fill: Canvas,
    filled: Rc<Cell<f64>>,
    going: RefCell<Option<adw::TimedAnimation>>,
}

fn number(style: &str) -> gtk::Label {
    let l = label("", style);
    l.add_css_class("monospace");
    l.set_xalign(1.);
    l.set_wrap(false);
    l.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    l.set_max_width_chars(if narrow() { 12 } else { 16 });
    l.set_visible(false);
    l
}

impl Row {
    pub fn new(tile: &impl IsA<gtk::Widget>, name: &str, tag: &str) -> Rc<Self> {
        let filled = Rc::new(Cell::new(0.));
        let part = filled.clone();
        let fill = Canvas::new(0, gtk::AccessibleRole::Presentation, move |me, snapshot, w, h| {
            snapshot.append_color(&me.color(), &graphene::Rect::new(0., 0., w * part.get() as f32, h));
        });
        fill.add_css_class("fill");
        let title = label(name, "row-name");
        // Narrow: the name has two lines to itself. The picture and the item's own page tell where it comes from.
        title.set_wrap(narrow());
        title.set_lines(if narrow() { 2 } else { 1 });
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let row = Self {
            root: gtk::Overlay::new(),
            open: gtk::Button::new(),
            names: gtk::Box::new(Horizontal, 8),
            lead: label("", "row-lead"),
            line: label("", "row-line"),
            bar: gtk::Box::new(Horizontal, 0),
            old: number("muted"),
            new: number(""),
            extra: adw::Bin::new(),
            end: adw::Bin::new(),
            fill,
            filled,
            going: RefCell::default(),
        };
        row.names.append(&title);
        if !tag.is_empty() && !narrow() {
            let tag = label(tag, "tag");
            tag.set_wrap(false);
            tag.set_valign(gtk::Align::Center);
            row.names.append(&tag);
        }
        row.lay_out(tile, name);
        Rc::new(row)
    }

    fn lay_out(&self, tile: &impl IsA<gtk::Widget>, name: &str) {
        // Without a sentence the name stands in the middle.
        self.line.set_visible(false);
        self.lead.set_visible(false);
        self.lead.set_wrap(false);
        // Beside the first line, also when the sentence has two.
        self.lead.set_valign(gtk::Align::Start);
        self.lines(1);
        self.bar.add_css_class("waiting");
        self.bar.set_halign(gtk::Align::Start);
        self.bar.set_visible(false);
        let below = gtk::Box::new(Horizontal, 4);
        below.append(&self.lead);
        below.append(&self.line);
        below.append(&self.bar);
        let text = column(2);
        text.set_hexpand(true);
        text.set_valign(gtk::Align::Center);
        text.append(&self.names);
        text.append(&below);
        let versions = column(0);
        versions.set_valign(gtk::Align::Center);
        versions.append(&self.old);
        versions.append(&self.new);
        let main = gtk::Box::new(Horizontal, 13);
        tile.set_valign(gtk::Align::Center);
        main.append(tile);
        main.append(&text);
        main.append(&versions);
        self.open.set_child(Some(&main));
        self.open.add_css_class("flat");
        self.open.add_css_class("row-open");
        self.open.set_hexpand(true);
        named(&self.open, name);
        self.extra.set_valign(gtk::Align::Center);
        self.end.set_valign(gtk::Align::Center);
        self.end.set_size_request(48, 48);
        let all = gtk::Box::new(Horizontal, 0);
        all.append(&self.open);
        all.append(&self.extra);
        all.append(&self.end);
        self.root.add_css_class("row");
        self.root.set_overflow(gtk::Overflow::Hidden);
        self.root.set_child(Some(&all));
        // A thin tint over the row: under it the row could not tell its own height.
        self.fill.set_can_target(false);
        self.root.add_overlay(&self.fill);
    }

    /// Rows that open nothing are no buttons for keyboard and screen reader.
    pub fn still(self: Rc<Self>) -> Rc<Self> {
        self.open.set_can_target(false);
        self.open.set_focusable(false);
        self
    }

    /// At most so many lines, but always two in a narrow window.
    pub fn lines(&self, n: i32) {
        self.line.set_lines(n.max(if narrow() { 2 } else { 1 }));
        self.line.set_ellipsize(gtk::pango::EllipsizeMode::End);
    }

    /// `lead` is a stronger first word. The whole sentence is also the tooltip.
    pub fn say(&self, lead: &str, text: &str) {
        self.lead.set_text(lead);
        self.lead.set_visible(!lead.is_empty());
        self.line.set_text(text);
        self.line.set_visible(true);
        self.open.set_tooltip_text(Some(text).filter(|t| t.chars().count() > 60));
        self.open.update_property(&[gtk::accessible::Property::Description(&format!("{lead} {text}"))]);
        self.bar.set_visible(false);
    }

    /// A quiet bar where the sentence will be.
    pub fn wait_for_words(&self) {
        self.line.set_visible(false);
        self.lead.set_visible(false);
        self.bar.set_visible(true);
    }

    pub fn versions(&self, old: &str, new: &str) {
        for (l, text) in [(&self.old, old), (&self.new, new)] {
            l.set_text(text);
            l.set_visible(!text.is_empty());
            l.set_width_chars(text.chars().count().min(7) as i32);
        }
    }

    pub fn extra(&self, widget: Option<&gtk::Button>) {
        self.extra.set_child(widget);
    }

    pub fn dim(&self, dim: bool) {
        if dim { self.root.add_css_class("later") } else { self.root.remove_css_class("later") }
    }

    /// A round tick box. `look` says what it shows while it is not ticked: "", "wait" or "look".
    pub fn tick(&self, name: &str, look: &str, on: bool) -> gtk::CheckButton {
        let tick = gtk::CheckButton::builder().active(on).build();
        tick.add_css_class("round");
        if !look.is_empty() {
            tick.add_css_class(look);
            tick.set_tooltip_text(Some("Tick it to have it anyway"));
        }
        tick.set_halign(gtk::Align::Center);
        named(&tick, &format!("Update {name}"));
        self.end.set_child(Some(&tick));
        tick
    }

    /// Puts the keyboard on the row (`open`) or on its tick, as far as it has one.
    pub fn take_focus(&self, open: bool) {
        if open || !self.end.child().is_some_and(|c| c.grab_focus()) {
            self.open.grab_focus();
        }
    }

    /// A round sign: finished, failed, waiting and so on. `words` is for screen readers and the tooltip.
    pub fn mark(&self, icon: &str, class: &str, words: &str) {
        let mark = if icon.is_empty() { gtk::Image::new() } else { gtk::Image::from_icon_name(icon) };
        mark.set_pixel_size(17);
        mark.add_css_class("mark");
        mark.add_css_class(class);
        mark.set_halign(gtk::Align::Center);
        mark.set_valign(gtk::Align::Center);
        mark.set_tooltip_text(Some(words));
        named(&mark, words);
        self.end.set_child(Some(&mark));
    }

    /// A small progress ring instead of the tick.
    pub fn arc(&self, part: f64, words: &str) {
        let arc = Canvas::new(30, gtk::AccessibleRole::Img, move |me, snapshot, w, h| {
            let cr = snapshot.append_cairo(&graphene::Rect::new(0., 0., w, h));
            draw_arc(&cr, &me.color(), w as f64, part);
        });
        self.put_arc(&arc, words);
    }

    /// The same, but it follows `fill`.
    pub fn running_arc(&self, words: &str) {
        let part = self.filled.clone();
        let arc = Canvas::new(30, gtk::AccessibleRole::Img, move |me, snapshot, w, h| {
            let cr = snapshot.append_cairo(&graphene::Rect::new(0., 0., w, h));
            draw_arc(&cr, &me.color(), w as f64, part.get().max(0.02));
        });
        self.put_arc(&arc, words);
    }

    fn put_arc(&self, arc: &Canvas, words: &str) {
        arc.add_css_class("ink-accent");
        arc.set_halign(gtk::Align::Center);
        arc.set_valign(gtk::Align::Center);
        named(arc, words);
        self.end.set_child(Some(arc));
    }

    /// Fills the row from the left.
    pub fn fill(self: &Rc<Self>, to: f64) {
        if let Some(old) = self.going.take() {
            old.pause();
        }
        let me = Rc::downgrade(self);
        let going = animate(&self.root, (self.filled.get(), to), 240, move |v| {
            if let Some(row) = me.upgrade() {
                row.filled.set(v);
                row.fill.queue_draw();
                if let Some(arc) = row.end.child() {
                    arc.queue_draw();
                }
            }
        });
        self.going.replace(Some(going));
    }

    /// The filled layer goes when the item is finished.
    pub fn empty(&self) {
        if let Some(old) = self.going.take() {
            old.pause();
        }
        self.filled.set(0.);
        self.fill.queue_draw();
    }
}

fn draw_arc(cr: &cairo::Context, c: &gdk::RGBA, size: f64, part: f64) {
    let (half, r) = (size / 2., size / 2. - 2.5);
    cr.set_line_width(3.4);
    cr.set_line_cap(cairo::LineCap::Round);
    for (to, alpha) in [(1., 0.2), (part, 1.)] {
        cr.set_source_rgba(c.red().into(), c.green().into(), c.blue().into(), alpha);
        cr.arc(half, half, r, -PI / 2., -PI / 2. + TAU * to);
        if let Err(e) = cr.stroke() {
            eprintln!("Drawing failed: {e}");
        }
    }
}

/// Rows of one group, close together, under a title with a number.
pub(super) fn group(title: &str, count: &str, link: Option<&gtk::Button>) -> (gtk::Box, gtk::Box) {
    let head = gtk::Box::new(Horizontal, 9);
    head.add_css_class("group");
    let name = label(title, "group-name");
    name.set_wrap(false);
    head.append(&name);
    let number = label(count, "group-count");
    number.set_hexpand(true);
    head.append(&number);
    if let Some(link) = link {
        head.append(link);
    }
    let list = column(3);
    list.add_css_class("rows");
    let all = column(0);
    all.append(&head);
    all.append(&list);
    (all, list)
}

/// A row with a title, a remark and something to set. In a narrow window the control goes below the words.
pub(super) fn setting(title: &str, remark: &str, control: &impl IsA<gtk::Widget>) -> gtk::Box {
    let text = column(1);
    text.append(&label(title, "row-name"));
    if !remark.is_empty() {
        let remark = label(remark, "row-line");
        remark.set_max_width_chars(46);
        text.append(&remark);
    }
    setting_with(&text, control)
}

pub(super) fn setting_with(text: &gtk::Box, control: &impl IsA<gtk::Widget>) -> gtk::Box {
    text.set_valign(gtk::Align::Center);
    control.set_valign(gtk::Align::Center);
    let row = gtk::Box::new(Horizontal, 13);
    row.add_css_class("row");
    row.add_css_class("setting");
    // A switch is small enough to stay beside the words, and stretching breaks its look.
    if control.is::<gtk::Switch>() {
        text.set_hexpand(true);
        row.append(text);
        row.append(control);
        return row;
    }
    let line = adw::WrapBox::builder().child_spacing(13).line_spacing(8).justify(adw::JustifyMode::Spread).justify_last_line(true).hexpand(true).valign(gtk::Align::Center).build();
    line.append(text);
    line.append(control);
    row.append(&line);
    row
}

/// A list to choose from. `f` hears the place of what the owner picks. Long lists can be searched.
pub(super) fn pick(names: &[String], chosen: Option<usize>, f: impl Fn(usize) + 'static) -> gtk::DropDown {
    let drop = gtk::DropDown::from_strings(&names.iter().map(String::as_str).collect::<Vec<_>>());
    // Long names are cut on the button and whole in the list.
    let short = gtk::SignalListItemFactory::new();
    short.connect_setup(|_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            let l = label("", "");
            l.set_wrap(false);
            l.set_ellipsize(gtk::pango::EllipsizeMode::End);
            l.set_max_width_chars(26);
            item.set_child(Some(&l));
        }
    });
    short.connect_bind(|_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>()
            && let (Some(l), Some(text)) = (item.child().and_downcast::<gtk::Label>(), item.item().and_downcast::<gtk::StringObject>())
        {
            l.set_text(&text.string());
        }
    });
    let whole = drop.factory();
    drop.set_factory(Some(&short));
    drop.set_list_factory(whole.as_ref());
    if names.len() > 10 {
        drop.set_expression(Some(gtk::PropertyExpression::new(gtk::StringObject::static_type(), gtk::Expression::NONE, "string")));
        drop.set_search_match_mode(gtk::StringFilterMatchMode::Substring);
        drop.set_enable_search(true);
    }
    drop.set_selected(chosen.map_or(gtk::INVALID_LIST_POSITION, |n| n as u32));
    drop.connect_selected_notify(move |d| {
        if d.selected() != gtk::INVALID_LIST_POSITION {
            f(d.selected() as usize);
        }
    });
    drop
}

/// Large picture, name and one line: the top of a page about one thing.
pub(super) fn page_head(tile: &gtk::Image, name: &str, line: &str) -> gtk::Box {
    let head = gtk::Box::new(Horizontal, 18);
    head.add_css_class("page-head");
    head.append(tile);
    let text = column(0);
    text.set_valign(gtk::Align::Center);
    text.append(&label(name, "hero-title"));
    text.append(&label(line, "muted"));
    head.append(&text);
    head
}
