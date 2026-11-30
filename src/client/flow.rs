//! The hero background, drawn on a 2D canvas: parallel lanes of jobs flowing to the
//! right, some of them changing lane, like tasks placed on runners by a scheduler.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use wasm_bindgen::JsCast;
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement};

use super::{all, on_passive, request_frame, watch_visibility, window};

const COLORS: [&str; 3] = ["#00ff9d", "#19e3d2", "#7cf7c9"];

struct Job {
    x: f64,
    /// Lane it is in, and the one it moves to.
    lane: f64,
    target: f64,
    speed: f64,
    length: f64,
    color: usize,
}

struct Scene {
    canvas: HtmlCanvasElement,
    ctx: CanvasRenderingContext2d,
    width: f64,
    height: f64,
    lanes: usize,
    jobs: Vec<Job>,
    seed: u32,
}

impl Scene {
    fn random(&mut self) -> f64 {
        self.seed = self
            .seed
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        f64::from(self.seed >> 8) / f64::from(1_u32 << 24)
    }

    /// Fits the canvas to its box, at the density of the screen (capped: phones).
    fn resize(&mut self) {
        let ratio = window().device_pixel_ratio().clamp(1.0, 2.0);
        let width = f64::from(self.canvas.client_width()).max(1.0);
        let height = f64::from(self.canvas.client_height()).max(1.0);
        self.canvas.set_width((width * ratio) as u32);
        self.canvas.set_height((height * ratio) as u32);
        let _ = self.ctx.set_transform(ratio, 0.0, 0.0, ratio, 0.0, 0.0);
        self.width = width;
        self.height = height;
        self.lanes = ((height / 46.0) as usize).clamp(6, 16);
        let count = ((width / 26.0) as usize).clamp(14, 56);
        self.jobs.clear();
        for _ in 0..count {
            let x = self.random() * width;
            let job = self.spawn(x);
            self.jobs.push(job);
        }
    }

    fn spawn(&mut self, x: f64) -> Job {
        let lane = (self.random() * self.lanes as f64).floor();
        Job {
            x,
            lane,
            target: lane,
            speed: 0.03 + self.random() * 0.09,
            length: 26.0 + self.random() * 70.0,
            color: (self.random() * COLORS.len() as f64) as usize % COLORS.len(),
        }
    }

    fn lane_y(&self, lane: f64) -> f64 {
        self.height * (lane + 0.5) / self.lanes as f64
    }

    fn draw(&mut self, dt: f64) {
        let ctx = self.ctx.clone();
        ctx.clear_rect(0.0, 0.0, self.width, self.height);
        ctx.set_line_cap("round");
        // The lanes.
        ctx.set_global_alpha(0.07);
        ctx.set_stroke_style_str("#9fb4c0");
        ctx.set_line_width(1.0);
        for lane in 0..self.lanes {
            let y = self.lane_y(lane as f64);
            ctx.begin_path();
            ctx.move_to(0.0, y);
            ctx.line_to(self.width, y);
            ctx.stroke();
        }
        // The jobs: a bright head and a fading trail.
        for i in 0..self.jobs.len() {
            let change = self.random();
            let pick = self.random();
            let lanes = self.lanes as f64;
            let job = &mut self.jobs[i];
            job.x += job.speed * dt;
            if (job.lane - job.target).abs() < 0.01 {
                job.lane = job.target;
                // Now and then, the scheduler moves a job to another lane.
                if change < 0.0016 * dt / 16.0 {
                    let step = if pick < 0.5 { -1.0 } else { 1.0 };
                    job.target = (job.lane + step).clamp(0.0, lanes - 1.0);
                }
            } else {
                job.lane += (job.target - job.lane) * (0.004 * dt).min(1.0);
            }
            if job.x - job.length > self.width {
                let fresh = self.spawn(-10.0);
                self.jobs[i] = fresh;
            }
            let job = &self.jobs[i];
            let y = self.lane_y(job.lane);
            ctx.set_stroke_style_str(COLORS[job.color]);
            ctx.set_line_width(2.0);
            const PARTS: usize = 6;
            for part in 0..PARTS {
                let from = job.x - job.length * (part + 1) as f64 / PARTS as f64;
                let to = job.x - job.length * part as f64 / PARTS as f64;
                ctx.set_global_alpha(0.5 * (1.0 - part as f64 / PARTS as f64).powi(2));
                ctx.begin_path();
                ctx.move_to(from, y);
                ctx.line_to(to, y);
                ctx.stroke();
            }
            ctx.set_global_alpha(0.9);
            ctx.set_fill_style_str(COLORS[job.color]);
            ctx.begin_path();
            let _ = ctx.arc(job.x, y, 2.2, 0.0, std::f64::consts::TAU);
            ctx.fill();
        }
        ctx.set_global_alpha(1.0);
    }
}

/// Starts every `canvas[data-flow]` of the page; each one only runs while on screen.
pub fn init() {
    for el in all("canvas[data-flow]") {
        let Ok(canvas) = el.dyn_into::<HtmlCanvasElement>() else {
            continue;
        };
        let Some(ctx) = canvas
            .get_context("2d")
            .ok()
            .flatten()
            .and_then(|c| c.dyn_into::<CanvasRenderingContext2d>().ok())
        else {
            continue;
        };
        let scene = Rc::new(RefCell::new(Scene {
            canvas: canvas.clone(),
            ctx,
            width: 1.0,
            height: 1.0,
            lanes: 8,
            jobs: Vec::new(),
            seed: 0x51ed_270b,
        }));
        scene.borrow_mut().resize();
        {
            let scene = scene.clone();
            on_passive(&window(), "resize", move |_: web_sys::Event| {
                scene.borrow_mut().resize();
            });
        }
        let visible = Rc::new(Cell::new(false));
        let running = Rc::new(Cell::new(false));
        watch_visibility(&canvas, 0.0, move |now| {
            visible.set(now);
            if !now || running.replace(true) {
                return;
            }
            let scene = scene.clone();
            let visible = visible.clone();
            let running = running.clone();
            let mut last = None;
            request_frame(move |time| {
                if !visible.get() {
                    running.set(false);
                    return false;
                }
                let before = last.replace(time).unwrap_or(time);
                scene.borrow_mut().draw((time - before).min(50.0));
                true
            });
        });
        let _ = canvas.class_list().add_1("is-live");
    }
}
