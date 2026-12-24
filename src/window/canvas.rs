//! A widget that draws itself with a closure. It is only drawn again when something asks for it.
use adw::{glib, gtk, prelude::*, subclass::prelude::*};
use std::cell::OnceCell;

type Draw = Box<dyn Fn(&Canvas, &gtk::Snapshot, f32, f32)>;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Canvas(pub OnceCell<Draw>);

    #[glib::object_subclass]
    impl ObjectSubclass for Canvas {
        const NAME: &'static str = "UpdateAllCanvas";
        type Type = super::Canvas;
        type ParentType = gtk::Widget;
    }
    impl ObjectImpl for Canvas {}
    impl WidgetImpl for Canvas {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let me = self.obj();
            if let Some(draw) = self.0.get() {
                draw(&me, snapshot, me.width() as f32, me.height() as f32);
            }
        }
    }
}

glib::wrapper! {
    pub struct Canvas(ObjectSubclass<imp::Canvas>) @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Canvas {
    pub fn new(size: i32, role: gtk::AccessibleRole, draw: impl Fn(&Canvas, &gtk::Snapshot, f32, f32) + 'static) -> Self {
        let me: Self = glib::Object::builder().property("accessible-role", role).build();
        me.set_size_request(size, size);
        // Set only here, so it is always free.
        assert!(me.imp().0.set(Box::new(draw)).is_ok());
        me
    }
}
