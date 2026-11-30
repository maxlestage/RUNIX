//! Page motion that CSS cannot do alone: scroll reveals, progress bar, a header that
//! hides, parallax, counters, scrambled labels, spotlights, magnetic buttons and copy
//! buttons. Everything degrades to a static page.

use std::cell::Cell;
use std::rc::Rc;

use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{
    HtmlElement, IntersectionObserver, IntersectionObserverEntry, IntersectionObserverInit,
};

use super::{all, later, matches, on, on_passive, reduced_motion, request_frame, root, window};

pub fn init() {
    let root = root();
    reveals();
    // Only now may the CSS hide what is not revealed yet: what is already on screen
    // was marked just above, so nothing blinks.
    let _ = root.class_list().add_1("hydrated");
    scroll_state();
    copy_buttons();
    remember_language(&root);
    if !reduced_motion() {
        super::flow::init();
        if matches("(hover: hover) and (pointer: fine)") {
            spotlights();
            magnetic();
        }
    }
}

fn observe(
    selector: &str,
    options: &IntersectionObserverInit,
    f: impl Fn(&IntersectionObserverEntry, &IntersectionObserver) + 'static,
) {
    let callback = Closure::<dyn Fn(js_sys::Array, IntersectionObserver)>::new(
        move |entries: js_sys::Array, io: IntersectionObserver| {
            for entry in entries.iter() {
                if let Ok(entry) = entry.dyn_into::<IntersectionObserverEntry>() {
                    f(&entry, &io);
                }
            }
        },
    );
    if let Ok(io) =
        IntersectionObserver::new_with_options(callback.as_ref().unchecked_ref(), options)
    {
        for el in all(selector) {
            io.observe(&el);
        }
    }
    callback.forget();
}

fn viewport_height() -> f64 {
    window()
        .inner_height()
        .ok()
        .and_then(|h| h.as_f64())
        .unwrap_or(800.0)
}

/// What happens when an element is revealed, besides its CSS transition.
fn revealed(el: &HtmlElement) {
    let _ = el.class_list().add_1("in");
    if reduced_motion() {
        return;
    }
    if el.has_attribute("data-count") {
        count(el);
    }
    if el.has_attribute("data-scramble") {
        scramble(el);
    }
}

/// `[data-reveal]` elements animate when they scroll into view. The observer reports
/// what is already on screen at once, without reading the layout during the load: the
/// reveal animations start from transparent anyway, so nothing blinks.
fn reveals() {
    let options = IntersectionObserverInit::new();
    options.set_threshold(&JsValue::from_f64(0.0));
    options.set_root_margin("0px 0px -6% 0px");
    observe("[data-reveal]:not(.in)", &options, |entry, io| {
        if entry.is_intersecting() {
            let target = entry.target();
            io.unobserve(&target);
            if let Ok(el) = target.dyn_into::<HtmlElement>() {
                revealed(&el);
            }
        }
    });
}

fn set(el: &HtmlElement, name: &str, value: &str) {
    let _ = el.style().set_property(name, value);
}

/// Progress bar, header style and visibility, parallax, and the progress of the
/// elements that follow the scroll (`[data-track]`: the roadmap line).
fn scroll_state() {
    let root = root();
    let header = all(".top");
    let still = reduced_motion();
    let parallax: Vec<(HtmlElement, f64)> = if still {
        Vec::new()
    } else {
        all("[data-speed]")
            .into_iter()
            .map(|el| {
                let speed = el
                    .get_attribute("data-speed")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0.0);
                (el, speed)
            })
            .collect()
    };
    let tracks = all("[data-track]");
    let last = Cell::new(0.0_f64);
    let update = move || {
        // Every read first, then every write: no layout forced in between.
        let y = window().scroll_y().unwrap_or(0.0);
        let height = viewport_height();
        let total = (f64::from(root.scroll_height()) - height).max(1.0);
        let shifts: Vec<Option<f64>> = parallax
            .iter()
            .map(|(el, speed)| {
                let rect = el.get_bounding_client_rect();
                (rect.bottom() > -200.0 && rect.top() < height + 200.0)
                    .then(|| -(rect.top() + rect.height() / 2.0 - height / 2.0) * speed)
            })
            .collect();
        let progress: Vec<f64> = tracks
            .iter()
            .map(|el| {
                let rect = el.get_bounding_client_rect();
                ((height * 0.7 - rect.top()) / rect.height().max(1.0)).clamp(0.0, 1.0)
            })
            .collect();
        set(
            &root,
            "--scroll",
            &format!("{:.4}", (y / total).clamp(0.0, 1.0)),
        );
        for el in &header {
            let list = el.class_list();
            let _ = list.toggle_with_force("is-scrolled", y > 12.0);
            let down = y > last.get() && y > 240.0;
            if (y - last.get()).abs() > 6.0 {
                let _ = list.toggle_with_force("is-hidden", down);
            }
        }
        if (y - last.get()).abs() > 6.0 {
            last.set(y);
        }
        for ((el, _), shift) in parallax.iter().zip(shifts) {
            if let Some(shift) = shift {
                set(el, "--py", &format!("{shift:.1}px"));
            }
        }
        for (el, progress) in tracks.iter().zip(progress) {
            set(el, "--track", &format!("{progress:.4}"));
        }
    };
    let update = Rc::new(update);
    // The first update waits until the next frame has been painted: the layout is then
    // clean, and reading the scroll position forces nothing.
    {
        let update = update.clone();
        request_frame(move |_| {
            let update = update.clone();
            later(0, move || update());
            false
        });
    }
    let ticking = Rc::new(Cell::new(false));
    for event in ["scroll", "resize"] {
        let update = update.clone();
        let ticking = ticking.clone();
        on_passive(&window(), event, move |_: web_sys::Event| {
            if ticking.replace(true) {
                return;
            }
            let update = update.clone();
            let ticking = ticking.clone();
            request_frame(move |_| {
                ticking.set(false);
                update();
                false
            });
        });
    }
}

/// `data-count="29"`: counts from zero to the number when revealed.
fn count(el: &HtmlElement) {
    let Some(target) = el
        .get_attribute("data-count")
        .and_then(|v| v.parse::<f64>().ok())
    else {
        return;
    };
    let el = el.clone();
    let mut start = None;
    request_frame(move |now| {
        let t0 = *start.get_or_insert(now);
        let t = ((now - t0) / 1400.0).min(1.0);
        let eased = 1.0 - (1.0 - t).powi(4);
        el.set_text_content(Some(&format!("{}", (target * eased).round() as i64)));
        t < 1.0
    });
}

/// `data-scramble`: the text settles letter by letter out of random glyphs.
fn scramble(el: &HtmlElement) {
    const GLYPHS: &[u8] = b"/\\[]{}<>=+*#_-";
    let Some(text) = el.text_content() else {
        return;
    };
    let chars: Vec<char> = text.chars().collect();
    let el = el.clone();
    let mut start = None;
    let mut seed = 0x9e37_79b9_u32;
    let mut frame = 0_u32;
    request_frame(move |now| {
        let t0 = *start.get_or_insert(now);
        let t = ((now - t0) / 900.0).min(1.0);
        frame += 1;
        // A new draw every third frame: readable flicker, not noise.
        if frame.is_multiple_of(3) || t >= 1.0 {
            let settled = (t * chars.len() as f64) as usize;
            let out: String = chars
                .iter()
                .enumerate()
                .map(|(i, &c)| {
                    if i < settled || c == ' ' || t >= 1.0 {
                        c
                    } else {
                        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        GLYPHS[(seed >> 24) as usize % GLYPHS.len()] as char
                    }
                })
                .collect();
            el.set_text_content(Some(&out));
        }
        t < 1.0
    });
}

/// `[data-copy]` buttons copy their text to the clipboard.
fn copy_buttons() {
    for button in all("[data-copy]") {
        let target = button.clone();
        on(&button, "click", move |_: web_sys::Event| {
            let Some(text) = target.get_attribute("data-copy") else {
                return;
            };
            let _ = window().navigator().clipboard().write_text(&text);
            let _ = target.class_list().add_1("is-copied");
            let target = target.clone();
            later(1600, move || {
                let _ = target.class_list().remove_1("is-copied");
            });
        });
    }
}

/// The language of the page is the one the static host opens next time.
fn remember_language(root: &HtmlElement) {
    if let (Some(lang), Ok(Some(storage))) = (root.get_attribute("lang"), window().local_storage())
    {
        let _ = storage.set_item("runix-lang", &lang);
    }
}

/// `.spot` cards light up under the pointer (`--mx`, `--my`).
fn spotlights() {
    for el in all(".spot") {
        let target = el.clone();
        on_passive(&el, "pointermove", move |e: web_sys::PointerEvent| {
            let rect = target.get_bounding_client_rect();
            set(
                &target,
                "--mx",
                &format!("{:.0}px", f64::from(e.client_x()) - rect.left()),
            );
            set(
                &target,
                "--my",
                &format!("{:.0}px", f64::from(e.client_y()) - rect.top()),
            );
        });
    }
}

/// `[data-magnetic]` buttons lean towards the pointer.
fn magnetic() {
    for el in all("[data-magnetic]") {
        let target = el.clone();
        on_passive(&el, "pointermove", move |e: web_sys::PointerEvent| {
            let rect = target.get_bounding_client_rect();
            let x = f64::from(e.client_x()) - rect.left() - rect.width() / 2.0;
            let y = f64::from(e.client_y()) - rect.top() - rect.height() / 2.0;
            set(&target, "--tx", &format!("{:.1}px", x * 0.22));
            set(&target, "--ty", &format!("{:.1}px", y * 0.3));
        });
        let target = el.clone();
        on_passive(&el, "pointerleave", move |_: web_sys::PointerEvent| {
            set(&target, "--tx", "0px");
            set(&target, "--ty", "0px");
        });
    }
}
