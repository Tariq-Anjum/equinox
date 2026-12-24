//! The one question for the password. The dialog stays until the password was accepted or the owner gives up.
use super::*;

pub(super) struct Asking {
    dialog: adw::Dialog,
    entry: gtk::PasswordEntry,
    lock: gtk::Image,
    title: gtk::Label,
    text: gtk::Label,
    cancel: gtk::Button,
    go: gtk::Button,
    /// The answer is on its way, so closing means nothing any more.
    sent: Cell<bool>,
}

fn explain(wrong: u32, what_for: &str) -> String {
    match wrong {
        0 => format!("{what_for} It goes straight to the system and is not saved."),
        1 => "That was not the right one. Please try again.".into(),
        _ => "That was not right either. After a third wrong one the computer locks your password for ten minutes.".into(),
    }
}

impl Asking {
    fn new() -> Self {
        let middle = |l: gtk::Label| {
            l.set_xalign(0.5);
            l.set_justify(gtk::Justification::Center);
            l
        };
        let lock = gtk::Image::from_icon_name("ua-lock-symbolic");
        lock.set_pixel_size(30);
        lock.add_css_class("lock");
        lock.set_halign(gtk::Align::Center);
        let entry = gtk::PasswordEntry::builder().show_peek_icon(true).activates_default(true).placeholder_text("Password").build();
        entry.add_css_class("password");
        named(&entry, "Password");
        let go = button("Go");
        go.add_css_class("main");
        Self {
            dialog: adw::Dialog::builder().content_width(390).build(),
            entry,
            lock,
            title: middle(label("", "dialog-title")),
            text: middle(label("", "explain")),
            cancel: button("Cancel"),
            go,
            sent: Cell::new(false),
        }
    }

    fn ask(&self, wrong: u32, what_for: &str) {
        self.sent.set(false);
        self.dialog.set_can_close(true);
        let title = if wrong == 0 { "Your password, once" } else { "Try again" };
        self.title.set_text(title);
        self.dialog.set_title(title);
        self.text.set_text(&explain(wrong, what_for));
        if wrong > 0 {
            self.text.add_css_class("wrong");
            self.text.announce(&self.text.text(), gtk::AccessibleAnnouncementPriority::High);
        }
        self.entry.set_text("");
        self.entry.set_sensitive(true);
        self.cancel.set_sensitive(true);
        ready(&self.go, false);
        self.entry.grab_focus();
    }

    /// Only what can be a password can be sent. The text itself is only read then.
    fn watch(&self) {
        let Some(field) = self.entry.delegate().and_downcast::<gtk::Text>() else { return };
        let odd = Rc::new(Cell::new(false));
        let seen = odd.clone();
        field.connect_insert_text(move |_, text, _| seen.set(seen.get() || text.contains(char::is_control)));
        let go = self.go.clone();
        field.connect_changed(move |field| {
            let length = field.text_length() as usize;
            if length == 0 {
                odd.set(false);
            }
            ready(&go, length > 0 && length <= Password::LONGEST && !odd.get());
        });
    }

    fn accepted(&self, text: &str) {
        self.lock.set_icon_name(Some("ua-check-symbolic"));
        self.lock.add_css_class("open");
        self.title.set_text("Thank you");
        self.text.remove_css_class("wrong");
        self.text.set_text(text);
        let dialog = self.dialog.clone();
        glib::timeout_add_local_once(Duration::from_millis(700), move || {
            dialog.force_close();
        });
    }

    fn lay_out(&self, demo: bool) {
        let two = gtk::Box::builder().spacing(10).homogeneous(true).margin_top(8).build();
        two.append(&self.cancel);
        two.append(&self.go);
        let all = column(8);
        all.add_css_class("ask");
        for w in [self.lock.upcast_ref::<gtk::Widget>(), self.title.upcast_ref(), self.text.upcast_ref(), self.entry.upcast_ref()] {
            all.append(w);
        }
        if demo {
            all.append(&label("Demo: any word works, except “wrong”.", "muted"));
        }
        all.append(&two);
        self.dialog.set_child(Some(&all));
        self.dialog.set_default_widget(Some(&self.go));
        self.dialog.set_focus(Some(&self.entry));
    }
}

impl Ui {
    /// `answer` gets `None` when the owner cancels. Called again for the same run after a wrong one.
    pub(super) fn ask_password(&self, wrong: u32, what_for: &str, answer: impl Fn(Option<Password>) + 'static) {
        if let Some(asking) = &*self.round.asking.borrow() {
            return asking.ask(wrong, what_for);
        }
        let asking = Rc::new(Asking::new());
        asking.lay_out(self.demo.is_some());
        asking.watch();
        let dialog = asking.dialog.clone();
        asking.cancel.connect_clicked(move |_| {
            dialog.close();
        });
        let answer = Rc::new(answer);
        let (me, send) = (Rc::downgrade(&asking), answer.clone());
        asking.go.connect_clicked(move |go| {
            if let Some(me) = me.upgrade()
                && let Ok(password) = Password::try_from(me.entry.text().to_string())
            {
                me.sent.set(true);
                me.dialog.set_can_close(false);
                send(Some(password));
                me.entry.set_text("");
                me.entry.set_sensitive(false);
                me.cancel.set_sensitive(false);
                ready(go, false);
                me.text.remove_css_class("wrong");
                me.text.set_text("Checking…");
            }
        });
        let me = Rc::downgrade(&asking);
        asking.dialog.connect_closed(move |_| {
            if me.upgrade().is_some_and(|me| !me.sent.get()) {
                answer(None);
            }
        });
        // Not the stop button, where a second Enter would do harm.
        if let Some((_, home, _)) = self.side.places.iter().find(|(p, ..)| *p == Page::Home) {
            let home = home.clone();
            asking.dialog.connect_closed(move |_| {
                home.grab_focus();
            });
        }
        asking.ask(wrong, what_for);
        asking.dialog.present(self.window.upgrade().as_ref());
        asking.entry.grab_focus();
        self.round.asking.replace(Some(asking));
    }

    /// The run goes on (`true`) or was refused. False when nothing was asked.
    pub(super) fn password_over(&self, accepted: bool) -> bool {
        let Some(asking) = self.round.asking.take() else { return false };
        if accepted {
            asking.accepted(if self.waits() { "It starts when the reading is done." } else { "It starts now." });
        } else {
            asking.sent.set(true);
            asking.dialog.force_close();
        }
        true
    }
}
