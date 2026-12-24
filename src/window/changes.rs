//! What changed in the build files of a community package, to be looked at. The text is from strangers: never markup, and nothing in it is hidden.
use super::{helpers::*, steps::unseen, *};
use gtk::pango;

/// Letters of the difference that are shown.
const MOST: usize = 20_000;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Added,
    Removed,
    Other,
}

/// Each line as it is shown, and whether that is all of it.
fn lines(diff: &str) -> (Vec<(Kind, String)>, bool) {
    let mut inside = false;
    let part: String = diff.chars().take(MOST).collect();
    let shown = part.split_terminator('\n').map(|l| {
        // Lines of the files themselves come after an @@ and always have a sign before them, so none of them can pass for a heading.
        inside = l.starts_with("@@") || inside && l.starts_with([' ', '+', '-', '\\']);
        let kind = match l.chars().next() {
            Some('+') if inside => Kind::Added,
            Some('-') if inside => Kind::Removed,
            _ => Kind::Other,
        };
        (kind, l.chars().map(|c| if c != '\t' && unseen(c) { c.escape_debug().to_string() } else { c.into() }).collect())
    });
    (shown.collect(), part.len() == diff.len())
}

/// Folded away. `None` when there is nothing to show.
pub(super) fn fold(item: &Item) -> Option<gtk::Expander> {
    let diff = item.meta.get(CHANGED_FILES).filter(|d| item.status == Status::Available && !d.trim().is_empty())?;
    let (lines, whole) = lines(diff);
    let (mut text, looks) = (String::new(), pango::AttrList::new());
    for (kind, line) in &lines {
        let start = text.len();
        text += line;
        // The sign, the weight and a tint that fits light and dark.
        let (weight, (r, g, b)) = match kind {
            Kind::Added => (pango::Weight::Bold, (0x2e2e, 0xc2c2, 0x7e7e)),
            Kind::Removed => (pango::Weight::Normal, (0xe0e0, 0x1b1b, 0x2424)),
            Kind::Other => (pango::Weight::Normal, (0, 0, 0)),
        };
        if *kind != Kind::Other {
            for mut look in [pango::AttrInt::new_weight(weight).upcast(), pango::AttrColor::new_background(r, g, b).upcast(), pango::AttrInt::new_background_alpha(0x3000).upcast()] {
                look.set_start_index(start as u32);
                look.set_end_index(text.len() as u32);
                looks.insert(look);
            }
        }
        text.push('\n');
    }
    let content = column(8);
    content.append(&label("+ is new, - is gone.", "muted-small"));
    if !whole {
        content.append(&label("This is only the beginning, because it is long. All of it is on the package's page in the store.", "warn-text"));
    }
    let code = label(text.trim_end_matches('\n'), "monospace");
    code.set_selectable(true);
    code.set_attributes(Some(&looks));
    content.append(&code);
    let fold = gtk::Expander::new(Some("What changed in its build files"));
    fold.set_child(Some(&content));
    Some(fold)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strangers_cannot_hide_anything_in_it() {
        let diff = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1,3 +1,3 @@\n \tsame\n--- a/x\n+<b>\u{202e}id\u{200b}\r\n\\ No newline at end of file\ndiff --git a/y b/y\n--- a/y\n";
        let (all, whole) = lines(diff);
        let kinds: Vec<Kind> = all.iter().map(|(k, _)| *k).collect();
        use Kind::*;
        // A removed line that looks like a heading is still a removed line.
        assert_eq!((kinds, whole), (vec![Other, Other, Other, Other, Other, Removed, Added, Other, Other, Other], true));
        assert_eq!((all[4].1.as_str(), all[6].1.as_str()), (" \tsame", "+<b>\\u{202e}id\\u{200b}\\r"));
    }

    #[test]
    fn a_long_one_is_cut_and_says_so() {
        let long = format!("@@\n{}", "+ü\n".repeat(MOST));
        let (all, whole) = lines(&long);
        assert!(!whole && all.iter().map(|(_, l)| l.chars().count() + 1).sum::<usize>() <= MOST + 1);
    }
}
