use std::{fs, path::Path};

use ab_glyph::{FontArc, PxScale};
use chrono::{Local, Timelike};
use image::{DynamicImage, GenericImageView, GrayImage, ImageBuffer, Luma, RgbaImage};
use imageproc::drawing::{draw_text_mut, text_size};
use serde::{Deserialize, Serialize};

use crate::i18n::Locale;
use crate::protocol::{DISPLAY_BUFFER_SIZE, DISPLAY_HEIGHT, DISPLAY_TEXT_MAX_CHARS, DISPLAY_WIDTH};

pub const SPLASH_MODE_STATIC: &str = "static";
pub const SPLASH_MODE_CLOCK: &str = "clock";
pub const SPLASH_MODE_CUSTOM: &str = "custom";
pub const SPLASH_MODE_DATE_TIME: &str = "date_time";
pub const SPLASH_MODES: &[&str] = &[
    SPLASH_MODE_STATIC,
    SPLASH_MODE_CLOCK,
    SPLASH_MODE_DATE_TIME,
    SPLASH_MODE_CUSTOM,
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SplashConfig {
    pub mode: String,
    pub interval: f64,
    pub idle_timeout: f64,
    pub template: String,
    pub font_size: u32,
    pub alignment: String,
    pub line_spacing: u32,
    /// How the date_time mode marks the seconds: "line", "dots" or "both".
    pub seconds_style: String,
    /// Whether the date_time colon blinks every second.
    pub blink_colon: bool,
}

pub const SECONDS_STYLES: &[&str] = &["both", "line", "dots"];

impl Default for SplashConfig {
    fn default() -> Self {
        Self {
            mode: SPLASH_MODE_STATIC.into(),
            interval: 2.0,
            idle_timeout: 2.0,
            template: String::new(),
            font_size: 12,
            alignment: "left".into(),
            line_spacing: 2,
            seconds_style: "both".into(),
            blink_colon: false,
        }
    }
}

impl SplashConfig {
    pub fn normalized(mut self) -> Self {
        // The old "Clock and date text" mode was removed: custom does the same.
        if self.mode == "text" {
            self.mode = SPLASH_MODE_CUSTOM.into();
            if self.template.trim().is_empty() {
                self.template = "{time}\n{date}".into();
            }
        }
        if !SPLASH_MODES.contains(&self.mode.as_str()) {
            self.mode = SPLASH_MODE_STATIC.into();
        }
        if !self.interval.is_finite() {
            self.interval = 2.0;
        }
        if !self.idle_timeout.is_finite() {
            self.idle_timeout = 2.0;
        }
        self.interval = self.interval.clamp(0.2, 86_400.0);
        self.idle_timeout = self.idle_timeout.clamp(0.2, 86_400.0);
        self.font_size = self.font_size.clamp(8, 24);
        if !matches!(self.alignment.as_str(), "left" | "center") {
            self.alignment = "left".into();
        }
        self.line_spacing = self.line_spacing.min(8);
        if !SECONDS_STYLES.contains(&self.seconds_style.as_str()) {
            self.seconds_style = "both".into();
        }
        self
    }
}

pub fn load_config(path: &Path) -> SplashConfig {
    try_load_config(path).unwrap_or_default()
}

pub fn try_load_config(path: &Path) -> Result<SplashConfig, String> {
    Ok(crate::storage::read_json::<SplashConfig>(path)?
        .unwrap_or_default()
        .normalized())
}

pub fn save_config(path: &Path, config: &SplashConfig) -> Result<(), String> {
    try_load_config(path)?;
    let bytes = serde_json::to_vec_pretty(&config.clone().normalized())
        .map_err(|error| error.to_string())?;
    crate::storage::write_json(path, &bytes)
}

pub fn load_buffer(path: &Path) -> Option<Vec<u8>> {
    let buffer = fs::read(path).ok()?;
    (buffer.len() == DISPLAY_BUFFER_SIZE).then_some(buffer)
}

pub fn save_buffer(path: &Path, buffer: &[u8]) -> Result<(), String> {
    if buffer.len() != DISPLAY_BUFFER_SIZE {
        return Err(format!("splash buffer must be {DISPLAY_BUFFER_SIZE} bytes"));
    }
    crate::storage::write_atomic(path, buffer)
}

pub fn open_image(path: &str) -> Result<DynamicImage, String> {
    let mut reader = image::ImageReader::open(path)
        .map_err(|error| error.to_string())?
        .with_guessed_format()
        .map_err(|error| error.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().map_err(|error| error.to_string())
}

#[derive(Clone, Debug)]
pub struct TimeInfo {
    pub time: String,
    pub time_short: String,
    pub date: String,
    pub date_short: String,
    pub weekday: String,
    pub weekday_short: String,
    pub second: u32,
    /// Short month name, such as Dec or Gru.
    pub month_short: String,
}

/// The current time, with dates and names in the screen's language and date format.
pub fn time_info(locale: &Locale) -> TimeInfo {
    let now = Local::now();
    let today = now.date_naive();
    TimeInfo {
        time: format!("{:02}:{:02}:{:02}", now.hour(), now.minute(), now.second()),
        time_short: format!("{:02}:{:02}", now.hour(), now.minute()),
        date: locale.date(today),
        date_short: locale.date_short(today),
        weekday: locale.weekday(today).into(),
        weekday_short: locale.weekday_short(today).into(),
        second: now.second(),
        month_short: locale.month_short(today).into(),
    }
}

pub fn render_template(template: &str, info: &TimeInfo) -> Vec<String> {
    let mut text = template.replace("\\n", "\n");
    for (key, value) in [
        ("{time}", info.time.as_str()),
        ("{time_short}", info.time_short.as_str()),
        ("{date}", info.date.as_str()),
        ("{date_short}", info.date_short.as_str()),
        ("{weekday}", info.weekday.as_str()),
        ("{weekday_short}", info.weekday_short.as_str()),
        ("{month}", info.month_short.as_str()),
    ] {
        text = text.replace(key, value);
    }
    let lines = if text.contains('\n') {
        text.lines().collect::<Vec<_>>()
    } else {
        text.split('|').collect::<Vec<_>>()
    };
    lines
        .into_iter()
        .take(4)
        .map(|line| line.trim().chars().take(16).collect())
        .collect()
}

/// The clock splash, sized for a 0.91" 128 × 32 OLED: HH:MM in digits about 24 px tall
/// across the screen, with a bar along the bottom edge that fills up over each minute.
/// Small text is unreadable at this size, so the date is left to the text and custom modes.
pub fn clock_buffer(info: &TimeInfo) -> Result<Vec<u8>, String> {
    const BAR_TOP: u32 = 30;
    let font = load_font(40, true)?;
    let digits = fitted_text(
        &info.time_short,
        &font,
        DISPLAY_WIDTH as u32 - 4,
        BAR_TOP - 3,
    );
    let mut image = GrayImage::new(DISPLAY_WIDTH as u32, DISPLAY_HEIGHT as u32);
    let x = (DISPLAY_WIDTH as u32 - digits.width()) / 2;
    let y = (BAR_TOP - 1).saturating_sub(digits.height()) / 2;
    image::imageops::overlay(&mut image, &digits, x as i64, y as i64);
    let filled = (info.second.min(59) + 1) * DISPLAY_WIDTH as u32 / 60;
    for bar_y in BAR_TOP..DISPLAY_HEIGHT as u32 {
        for bar_x in 0..filled {
            image.put_pixel(bar_x, bar_y, Luma([255]));
        }
    }
    Ok(image_to_buffer(&image))
}

/// The date-and-time splash for the 128 × 32 OLED: big HH:MM on the left, the seconds in an inverted badge on the right, and a date strip
/// ("SAT 19.12.2026", in the screen's language and date format) along the bottom, under a line that fills over each minute, with two
/// dots that close in on the date as the minute passes.
pub fn date_time_buffer(info: &TimeInfo, config: &SplashConfig) -> Result<Vec<u8>, String> {
    const TOP_HEIGHT: u32 = 22;
    const BADGE_WIDTH: u32 = 38;
    let font = load_font(40, true)?;
    let mut image = GrayImage::new(DISPLAY_WIDTH as u32, DISPLAY_HEIGHT as u32);

    let time_width = DISPLAY_WIDTH as u32 - BADGE_WIDTH - 4;
    let time = fitted_text(&info.time_short, &font, time_width, TOP_HEIGHT);
    let time_x = (time_width - time.width()) / 2;
    let time_y = (TOP_HEIGHT - time.height()) / 2;
    // HH:MM is fitted once with its colon, so blinking never moves the digits.
    let colon_hidden = config.blink_colon && info.second % 2 == 1;
    let colon = time.width() * 2 / 5..time.width() * 3 / 5;
    for (x, y, pixel) in time.enumerate_pixels() {
        if pixel[0] >= 128 && !(colon_hidden && colon.contains(&x)) {
            image.put_pixel(time_x + x, time_y + y, Luma([255]));
        }
    }

    // Seconds: dark digits in a lit badge with clipped corners.
    let badge_x = DISPLAY_WIDTH as u32 - BADGE_WIDTH;
    for y in 0..TOP_HEIGHT {
        for x in badge_x..DISPLAY_WIDTH as u32 {
            let corner =
                (y == 0 || y == TOP_HEIGHT - 1) && (x == badge_x || x == DISPLAY_WIDTH as u32 - 1);
            if !corner {
                image.put_pixel(x, y, Luma([255]));
            }
        }
    }
    let seconds = fitted_text(
        &format!("{:02}", info.second.min(59)),
        &font,
        BADGE_WIDTH - 8,
        TOP_HEIGHT - 6,
    );
    let seconds_x = badge_x + (BADGE_WIDTH - seconds.width()) / 2;
    let seconds_y = (TOP_HEIGHT - seconds.height()) / 2;
    for (x, y, pixel) in seconds.enumerate_pixels() {
        if pixel[0] >= 128 {
            image.put_pixel(seconds_x + x, seconds_y + y, Luma([0]));
        }
    }

    // A line under the time that fills over each minute, then the date strip.
    if config.seconds_style != "dots" {
        let filled = (info.second.min(59) + 1) * DISPLAY_WIDTH as u32 / 60;
        for x in 0..filled {
            image.put_pixel(x, TOP_HEIGHT, Luma([255]));
        }
    }
    let date = format!("{} {}", info.weekday_short, info.date).to_uppercase();
    let date_text = fitted_text(&date, &font, 100, 8);
    let strip_y = DISPLAY_HEIGHT as u32 - date_text.height();
    let date_x = (DISPLAY_WIDTH as u32 - date_text.width()) / 2;
    image::imageops::overlay(&mut image, &date_text, date_x as i64, strip_y as i64);
    // Two dots that travel in from the edges and meet beside the date as the minute ends.
    let dot_y = strip_y + date_text.height() / 2 - 1;
    let left_dot = info.second.min(59) * date_x.saturating_sub(4) / 59;
    let right_dot = DISPLAY_WIDTH as u32 - 2 - left_dot;
    if config.seconds_style != "line" {
        for x in [left_dot, right_dot] {
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                image.put_pixel(x + dx, dot_y + dy, Luma([255]));
            }
        }
    }
    Ok(image_to_buffer(&image))
}

/// The default Discord status screen: a microphone or headphones icon on the left, crossed
/// out when it is off, then a large title and a detail line, or a level bar for volumes.
pub fn discord_buffer(screen: &crate::actions::DiscordScreen) -> Result<Vec<u8>, String> {
    const ICON: i32 = 30;
    const RIGHT: u32 = 38;
    let font = load_font(40, true)?;
    let mut image = GrayImage::new(DISPLAY_WIDTH as u32, DISPLAY_HEIGHT as u32);
    let mut set = |x: i32, y: i32, lit: bool| {
        if (0..DISPLAY_WIDTH as i32).contains(&x) && (0..DISPLAY_HEIGHT as i32).contains(&y) {
            image.put_pixel(x as u32, y as u32, Luma([if lit { 255 } else { 0 }]));
        }
    };
    let ring = |x: i32, y: i32, cx: f32, cy: f32, r: f32| {
        let d = ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt();
        d >= r - 1.6 && d <= r + 0.4
    };
    for y in 0..ICON {
        for x in 0..ICON {
            let lit = if screen.headphones {
                // Headband arc over two ear cups.
                (y <= 17 && ring(x, y, 14.5, 17.0, 12.5))
                    || ((2..=8).contains(&x) && (16..=28).contains(&y))
                    || ((21..=27).contains(&x) && (16..=28).contains(&y))
            } else {
                // Capsule, the cradle under it, the stand and its base.
                let capsule = (10..=19).contains(&x)
                    && ((6..=14).contains(&y)
                        || ((x as f32 - 14.5).powi(2) + (y as f32 - 6.0).powi(2)) <= 20.5
                        || ((x as f32 - 14.5).powi(2) + (y as f32 - 14.0).powi(2)) <= 20.5);
                let cradle = (12..=22).contains(&y) && ring(x, y, 14.5, 12.0, 9.5);
                let stand = (13..=16).contains(&x) && (22..=26).contains(&y);
                let base = (8..=21).contains(&x) && (26..=28).contains(&y);
                capsule || cradle || stand || base
            };
            set(x, y, lit);
        }
    }
    if screen.crossed {
        // A dark cut with a lit slash inside, corner to corner.
        for step in 0..=ICON * 4 {
            let t = step as f32 / (ICON * 4) as f32;
            let (x, y) = (1.0 + t * 27.0, 1.0 + t * 27.0);
            for dy in -2..=2 {
                let lit = (-1..=0).contains(&dy);
                set(x as i32, y as i32 + dy, lit);
            }
        }
    }

    let width = DISPLAY_WIDTH as u32 - RIGHT;
    let title = fitted_text(&screen.title, &font, width - 2, 14);
    image::imageops::overlay(
        &mut image,
        &title,
        RIGHT as i64,
        (16 - title.height() as i64) / 2 + 1,
    );
    match screen.level {
        Some(level) => {
            let text = fitted_text(&screen.detail, &font, 32, 9);
            image::imageops::overlay(&mut image, &text, RIGHT as i64, 21);
            let (left, right) = (RIGHT + 36, DISPLAY_WIDTH as u32 - 2);
            let filled = left + ((right - left) as f32 * level).round() as u32;
            for y in 20..=30u32 {
                for x in left..=right {
                    let edge = y == 20 || y == 30 || x == left || x == right;
                    let inside =
                        (22..=28).contains(&y) && x >= left + 2 && x + 2 <= filled.max(left + 2);
                    if edge || inside {
                        image.put_pixel(x, y, Luma([255]));
                    }
                }
            }
        }
        None => {
            let detail = fitted_text(&screen.detail, &font, width - 2, 8);
            image::imageops::overlay(&mut image, &detail, RIGHT as i64, 22);
        }
    }
    // A thin divider between the icon and the text.
    for y in 3..29 {
        image.put_pixel(RIGHT - 4, y, Luma([255]));
    }
    Ok(image_to_buffer(&image))
}

/// The media screen: a play, pause or stop symbol (or a crossed-out note when nothing is
/// playing) on the left, the track title in large text and the artist under it.
pub fn media_buffer(screen: &crate::system::MediaScreen) -> Result<Vec<u8>, String> {
    use crate::system::MediaIcon;
    const RIGHT: u32 = 38;
    let font = load_font(40, true)?;
    let mut image = GrayImage::new(DISPLAY_WIDTH as u32, DISPLAY_HEIGHT as u32);
    let mut set = |x: i32, y: i32, lit: bool| {
        if (0..DISPLAY_WIDTH as i32).contains(&x) && (0..DISPLAY_HEIGHT as i32).contains(&y) {
            image.put_pixel(x as u32, y as u32, Luma([if lit { 255 } else { 0 }]));
        }
    };
    for y in 0..30i32 {
        for x in 0..30i32 {
            let lit = match screen.icon {
                // A triangle pointing right.
                MediaIcon::Play => (7..=26).contains(&x) && (y - 15).abs() * 2 <= (26 - x),
                MediaIcon::Pause => {
                    (6..=24).contains(&y) && ((7..=12).contains(&x) || (17..=22).contains(&x))
                }
                MediaIcon::Stop => (6..=24).contains(&y) && (5..=23).contains(&x),
                MediaIcon::Nothing => {
                    // A beamed pair of notes.
                    let head = |cx: f32, cy: f32| {
                        ((x as f32 - cx) / 4.2).powi(2) + ((y as f32 - cy) / 3.2).powi(2) <= 1.0
                    };
                    head(8.0, 23.0)
                        || head(21.0, 20.0)
                        || ((11..=12).contains(&x) && (6..=23).contains(&y))
                        || ((24..=25).contains(&x) && (3..=20).contains(&y))
                        || ((11..=25).contains(&x) && {
                            let top = 6 - (x - 11) * 3 / 14;
                            (top..=top + 3).contains(&y)
                        })
                }
            };
            set(x, y, lit);
        }
    }
    if screen.icon == MediaIcon::Nothing {
        for step in 0..=120 {
            let t = step as f32 / 120.0;
            let (x, y) = (1.0 + t * 27.0, 1.0 + t * 27.0);
            for dy in -2..=2 {
                set(x as i32, y as i32 + dy, (-1..=0).contains(&dy));
            }
        }
    }
    for y in 3..29 {
        image.put_pixel(RIGHT - 4, y, Luma([255]));
    }

    let width = DISPLAY_WIDTH as u32 - RIGHT - 1;
    let title = fitted_line(&screen.title.to_uppercase(), &font, width, 13, 9);
    if screen.detail.is_empty() {
        let y = (DISPLAY_HEIGHT as i64 - title.height() as i64) / 2;
        image::imageops::overlay(&mut image, &title, RIGHT as i64, y);
    } else {
        image::imageops::overlay(
            &mut image,
            &title,
            RIGHT as i64,
            (16 - title.height() as i64) / 2 + 1,
        );
        let detail = fitted_line(&screen.detail.to_uppercase(), &font, width, 8, 7);
        image::imageops::overlay(&mut image, &detail, RIGHT as i64, 22);
    }
    Ok(image_to_buffer(&image))
}

/// The system volume screen: a speaker with sound waves (crossed out when muted or
/// unavailable), VOLUME in large text, and the percentage beside a level bar.
pub fn volume_buffer(
    status: &crate::system::VolumeStatus,
    locale: &crate::i18n::Locale,
) -> Result<Vec<u8>, String> {
    const RIGHT: u32 = 38;
    let font = load_font(40, true)?;
    let mut image = GrayImage::new(DISPLAY_WIDTH as u32, DISPLAY_HEIGHT as u32);
    let level = status.level.min(100);
    let crossed = status.muted || !status.available;
    // More waves for a louder volume: none at 0, up to three.
    let waves = if crossed {
        0
    } else {
        (level as f32 / 34.0).ceil() as u32
    };
    let mut set = |x: i32, y: i32, lit: bool| {
        if (0..DISPLAY_WIDTH as i32).contains(&x) && (0..DISPLAY_HEIGHT as i32).contains(&y) {
            image.put_pixel(x as u32, y as u32, Luma([if lit { 255 } else { 0 }]));
        }
    };
    for y in 0..30i32 {
        for x in 0..30i32 {
            let body = (2..=6).contains(&x) && (11..=19).contains(&y);
            let cone = (7..=14).contains(&x) && (y - 15).abs() <= 4 + (x - 7);
            let wave = (1..=waves).any(|index| {
                let r = 3.0 + index as f32 * 4.5;
                let d = ((x as f32 - 13.0).powi(2) + (y as f32 - 15.0).powi(2)).sqrt();
                x > 15 && d >= r - 1.4 && d <= r + 0.2 && (y - 15).abs() as f32 <= r * 0.75
            });
            set(x, y, body || cone || wave);
        }
    }
    if crossed {
        for step in 0..=120 {
            let t = step as f32 / 120.0;
            let (x, y) = (1.0 + t * 27.0, 1.0 + t * 27.0);
            for dy in -2..=2 {
                set(x as i32, y as i32 + dy, (-1..=0).contains(&dy));
            }
        }
    }
    for y in 3..29 {
        image.put_pixel(RIGHT - 4, y, Luma([255]));
    }

    let width = DISPLAY_WIDTH as u32 - RIGHT - 1;
    let title = fitted_line(&locale.text("volume").to_uppercase(), &font, width, 13, 9);
    image::imageops::overlay(
        &mut image,
        &title,
        RIGHT as i64,
        (16 - title.height() as i64) / 2 + 1,
    );
    if !status.available {
        let detail = fitted_line(
            &locale.text("unavailable").to_uppercase(),
            &font,
            width,
            8,
            7,
        );
        image::imageops::overlay(&mut image, &detail, RIGHT as i64, 22);
        return Ok(image_to_buffer(&image));
    }
    let label = if status.muted {
        locale.text("muted").to_uppercase()
    } else {
        format!("{level}%")
    };
    let text = fitted_text(&label, &font, 34, 9);
    image::imageops::overlay(&mut image, &text, RIGHT as i64, 21);
    let (left, right) = (RIGHT + 38, DISPLAY_WIDTH as u32 - 2);
    let filled = left + ((right - left) * level) / 100;
    for y in 20..=30u32 {
        for x in left..=right {
            let edge = y == 20 || y == 30 || x == left || x == right;
            let inside = !status.muted
                && (22..=28).contains(&y)
                && x >= left + 2
                && x + 2 <= filled.max(left + 2);
            // A muted bar keeps its level as a dotted outline of the fill.
            let dotted = status.muted && y == 25 && x > left + 1 && x + 1 < filled && x % 2 == 0;
            if edge || inside || dotted {
                image.put_pixel(x, y, Luma([255]));
            }
        }
    }
    Ok(image_to_buffer(&image))
}

/// Like `fitted_text`, but a text that would have to shrink below `min_height` to fit is
/// cut short with ".." instead, so long titles stay readable.
fn fitted_line(
    text: &str,
    font: &FontArc,
    max_width: u32,
    max_height: u32,
    min_height: u32,
) -> GrayImage {
    let mut candidate = text.trim().to_owned();
    let mut cut = false;
    loop {
        let shown = if cut {
            format!("{}..", candidate.trim_end())
        } else {
            candidate.clone()
        };
        let rendered = fitted_text(&shown, font, max_width, max_height);
        if (rendered.height() >= min_height && rendered.width() <= max_width)
            || candidate.chars().count() <= 1
        {
            return rendered;
        }
        candidate.pop();
        cut = true;
    }
}

/// Renders `text` at the largest size whose lit pixels fit in `max_width` × `max_height`,
/// cropped to those pixels. Font metrics put a lot of empty space above digits, so fitting
/// the drawn pixels rather than the font size is what makes the digits fill the screen.
fn fitted_text(text: &str, font: &FontArc, max_width: u32, max_height: u32) -> GrayImage {
    let mut best = GrayImage::new(1, 1);
    // Drawn pixels are never taller than about 0.75 of the font size, so larger sizes
    // than this cannot fit and are skipped.
    let largest = (max_height * 2).clamp(8, 64);
    for size in (8..=largest).rev() {
        let scale = PxScale::from(size as f32);
        let (width, _) = text_size(scale, font, text);
        let mut canvas = GrayImage::new(width + 8, size * 2);
        draw_text_mut(&mut canvas, Luma([255]), 4, 0, scale, font, text);
        let lit = canvas
            .enumerate_pixels()
            .filter(|(_, _, pixel)| pixel[0] >= 128)
            .map(|(x, y, _)| (x, y));
        let (mut left, mut top, mut right, mut bottom) = (u32::MAX, u32::MAX, 0, 0);
        for (x, y) in lit {
            left = left.min(x);
            top = top.min(y);
            right = right.max(x);
            bottom = bottom.max(y);
        }
        if left > right {
            continue;
        }
        let (width, height) = (right - left + 1, bottom - top + 1);
        best = image::imageops::crop_imm(&canvas, left, top, width, height).to_image();
        if width <= max_width && height <= max_height {
            break;
        }
    }
    best
}

pub fn text_buffer(
    lines: &[String],
    font_size: u32,
    alignment: &str,
    line_spacing: u32,
) -> Result<Vec<u8>, String> {
    let font_size = font_size.clamp(8, 24) as f32;
    let line_spacing = line_spacing.min(8) as i32;
    let font = load_font(font_size as u32, true)?;
    let center = alignment == "center";
    let width = DISPLAY_WIDTH as i32;
    let height = DISPLAY_HEIGHT as i32;

    // Keep only the lines that fit on the screen at this size.
    let lines: Vec<String> = lines
        .iter()
        .map(|line| line.trim().chars().take(DISPLAY_TEXT_MAX_CHARS).collect())
        .collect();
    let mut shown = 0;
    let mut block_height = 0;
    for index in 0..lines.len() {
        let next = block_height + if index > 0 { line_spacing } else { 0 } + font_size as i32;
        if next > height {
            break;
        }
        block_height = next;
        shown += 1;
    }

    let mut image = GrayImage::new(DISPLAY_WIDTH as u32, DISPLAY_HEIGHT as u32);
    let mut y = if center {
        (height - block_height) / 2
    } else {
        0
    };
    for text in lines.iter().take(shown) {
        // A line wider than the screen is drawn smaller so it is not cut off.
        let mut size = font_size;
        while size > 8.0 && text_width(text, &font, size) as i32 > width {
            size -= 1.0;
        }
        let x = if center {
            ((width - text_width(text, &font, size) as i32) / 2).max(0)
        } else {
            0
        };
        let y_offset = ((font_size - size) / 2.0) as i32;
        draw_text_mut(
            &mut image,
            Luma([255]),
            x,
            y + y_offset,
            PxScale::from(size),
            &font,
            text,
        );
        y += font_size as i32 + line_spacing;
    }
    Ok(image_to_buffer(&image))
}

pub fn image_to_oled_buffer(source: &DynamicImage, invert: bool) -> Result<Vec<u8>, String> {
    let (source_width, source_height) = source.dimensions();
    if source_width == 0 || source_height == 0 {
        return Err("Image is empty".into());
    }
    let rgb = source.to_rgb8();
    let mut buffer = vec![0; DISPLAY_BUFFER_SIZE];
    for y in 0..DISPLAY_HEIGHT {
        let source_y = y * source_height as usize / DISPLAY_HEIGHT;
        for x in 0..DISPLAY_WIDTH {
            let source_x = x * source_width as usize / DISPLAY_WIDTH;
            let pixel = rgb.get_pixel(source_x as u32, source_y as u32);
            let [red, green, blue] = pixel.0;
            let luminance =
                (red as usize * 299 + green as usize * 587 + blue as usize * 114) / 1000;
            let lit = if invert {
                luminance >= 128
            } else {
                luminance < 128
            };
            if lit {
                buffer[x + (y / 8) * DISPLAY_WIDTH] |= 1 << (y & 7);
            }
        }
    }
    Ok(buffer)
}

pub fn buffer_to_image(buffer: &[u8]) -> Result<GrayImage, String> {
    if buffer.len() != DISPLAY_BUFFER_SIZE {
        return Err(format!("image buffer must be {DISPLAY_BUFFER_SIZE} bytes"));
    }
    let mut image = GrayImage::new(DISPLAY_WIDTH as u32, DISPLAY_HEIGHT as u32);
    for y in 0..DISPLAY_HEIGHT {
        for x in 0..DISPLAY_WIDTH {
            if buffer[x + (y / 8) * DISPLAY_WIDTH] & (1 << (y & 7)) != 0 {
                image.put_pixel(x as u32, y as u32, Luma([255]));
            }
        }
    }
    Ok(image)
}

pub fn lines_image(lines: &[String]) -> Result<GrayImage, String> {
    let font = load_font(8, false)?;
    let mut image = GrayImage::new(DISPLAY_WIDTH as u32, DISPLAY_HEIGHT as u32);
    for (index, line) in lines.iter().take(4).enumerate() {
        let text: String = line.chars().take(16).collect();
        draw_text_mut(
            &mut image,
            Luma([255]),
            0,
            index as i32 * 8,
            PxScale::from(8.0),
            &font,
            &text,
        );
    }
    Ok(image)
}

pub fn preview_rgba(image: &GrayImage) -> RgbaImage {
    let scaled = image::imageops::resize(image, 256, 64, image::imageops::FilterType::Nearest);
    ImageBuffer::from_fn(256, 64, |x, y| {
        let value = scaled.get_pixel(x, y)[0];
        image::Rgba([value, value, value, 255])
    })
}

pub fn image_buffer_preview(buffer: &[u8]) -> Result<RgbaImage, String> {
    Ok(preview_rgba(&buffer_to_image(buffer)?))
}

fn load_font(size: u32, bold: bool) -> Result<FontArc, String> {
    let windows = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "C:/Windows".into());
    load_font_from(&windows.join("Fonts"), size, bold)
}

fn load_font_from(directory: &Path, size: u32, bold: bool) -> Result<FontArc, String> {
    let names = if bold {
        ["consolab.ttf", "consola.ttf", "courbd.ttf", "cour.ttf"]
    } else {
        ["consola.ttf", "consolab.ttf", "courbd.ttf", "cour.ttf"]
    };
    for name in names {
        if let Ok(bytes) = fs::read(directory.join(name))
            && let Ok(font) = FontArc::try_from_vec(bytes)
        {
            return Ok(font);
        }
    }
    Err(format!(
        "Cannot render OLED text at {size} px: no supported Windows font is available"
    ))
}

fn text_width(text: &str, font: &FontArc, size: f32) -> u32 {
    text_size(PxScale::from(size), font, text).0
}

fn image_to_buffer(image: &GrayImage) -> Vec<u8> {
    let mut buffer = vec![0; DISPLAY_BUFFER_SIZE];
    for y in 0..DISPLAY_HEIGHT {
        for x in 0..DISPLAY_WIDTH {
            if image.get_pixel(x as u32, y as u32)[0] >= 128 {
                buffer[x + (y / 8) * DISPLAY_WIDTH] |= 1 << (y & 7);
            }
        }
    }
    buffer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_fonts_oversized_images_and_bad_buffers_are_recoverable() {
        let directory = crate::storage::test_directory("assets");
        assert!(load_font_from(&directory, 12, true).is_err());
        let path = directory.join("wide.png");
        image::RgbImage::new(8193, 1).save(&path).unwrap();
        assert!(open_image(&path.to_string_lossy()).is_err());
        let buffer_path = directory.join("splash.bin");
        save_buffer(&buffer_path, &vec![0x55; DISPLAY_BUFFER_SIZE]).unwrap();
        assert!(save_buffer(&buffer_path, &[0; 511]).is_err());
        assert_eq!(
            load_buffer(&buffer_path).unwrap(),
            vec![0x55; DISPLAY_BUFFER_SIZE]
        );
        let config = SplashConfig {
            interval: f64::MAX,
            idle_timeout: f64::NAN,
            ..SplashConfig::default()
        }
        .normalized();
        assert_eq!(config.interval, 86_400.0);
        assert_eq!(config.idle_timeout, 2.0);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn splash_values_are_clamped_and_unknown_placeholders_are_kept() {
        let config = SplashConfig {
            font_size: 100,
            line_spacing: 20,
            interval: 0.0,
            alignment: "bad".into(),
            ..SplashConfig::default()
        }
        .normalized();
        assert_eq!(config.font_size, 24);
        assert_eq!(config.line_spacing, 8);
        assert_eq!(config.interval, 0.2);
        assert_eq!(config.alignment, "left");
        let info = TimeInfo {
            time: "12:34:56".into(),
            time_short: "12:34".into(),
            date: "01.02.2026".into(),
            date_short: "01/02".into(),
            weekday: "Monday".into(),
            weekday_short: "Mon".into(),
            second: 56,
            month_short: "Feb".into(),
        };
        assert_eq!(
            render_template("{time_short} | {cpu}", &info),
            vec!["12:34", "{cpu}"]
        );
    }

    #[test]
    fn discord_screen_draws_icon_title_and_level() {
        use crate::actions::discord_status_screen;
        let locale = crate::i18n::Locale::default();
        let settings = serde_json::json!({
            "mute": true, "deaf": false, "input": {"volume": 60.0}, "output": {"volume": 100.0}
        });
        let dump = std::env::var_os("KEYCORUSTED_DISCORD_PNG");
        for (index, (value, settings)) in [
            (
                "discord-mute",
                serde_json::json!({"mute": false, "deaf": false}),
            ),
            ("discord-mute", settings.clone()),
            (
                "discord-deafen",
                serde_json::json!({"mute": true, "deaf": true}),
            ),
            ("discord-volume-up", settings.clone()),
            ("discord-output-up", settings.clone()),
        ]
        .into_iter()
        .enumerate()
        {
            let screen = discord_status_screen(value, &settings, &locale).unwrap();
            let buffer = discord_buffer(&screen).unwrap();
            assert_eq!(buffer.len(), DISPLAY_BUFFER_SIZE);
            let icon_lit = (0..30)
                .flat_map(|x| (0..30).map(move |y| (x, y)))
                .filter(|&(x, y)| buffer[x + (y / 8) * DISPLAY_WIDTH] & (1 << (y & 7)) != 0)
                .count();
            assert!(icon_lit > 60, "{value}: icon missing");
            if let Some(directory) = &dump {
                image_buffer_preview(&buffer)
                    .unwrap()
                    .save(std::path::Path::new(directory).join(format!("discord{index}.png")))
                    .unwrap();
            }
        }
        let muted = discord_status_screen("discord-mute", &settings, &locale).unwrap();
        assert!(muted.crossed && !muted.headphones);
        let volume = discord_status_screen("discord-output-up", &settings, &locale).unwrap();
        assert_eq!(volume.level, Some(1.0));
    }

    #[test]
    fn media_screen_draws_icon_title_and_artist() {
        use crate::system::{MediaStatus, media_screen};
        let locale = crate::i18n::Locale::default();
        let status = |title: &str, artist: &str, state: &str| MediaStatus {
            title: title.into(),
            artist: artist.into(),
            status: state.into(),
            available: true,
            error: String::new(),
        };
        let dump = std::env::var_os("KEYCORUSTED_MEDIA_PNG");
        for (index, status) in [
            status("Bohemian Rhapsody", "Queen", "Playing"),
            status(
                "A very long track title that will not fit",
                "Some Artist Name Here",
                "Paused",
            ),
            status("Intro", "", "Stopped"),
            status("", "", "Closed"),
            MediaStatus::default(),
        ]
        .iter()
        .enumerate()
        {
            let buffer = media_buffer(&media_screen(status, &locale)).unwrap();
            assert_eq!(buffer.len(), DISPLAY_BUFFER_SIZE);
            let lit = |x0: usize, x1: usize| {
                (x0..x1)
                    .flat_map(|x| (0..DISPLAY_HEIGHT).map(move |y| (x, y)))
                    .filter(|&(x, y)| buffer[x + (y / 8) * DISPLAY_WIDTH] & (1 << (y & 7)) != 0)
                    .count()
            };
            assert!(lit(0, 30) > 60, "icon missing for screen {index}");
            assert!(
                lit(38, DISPLAY_WIDTH) > 60,
                "text missing for screen {index}"
            );
            if let Some(directory) = &dump {
                image_buffer_preview(&buffer)
                    .unwrap()
                    .save(std::path::Path::new(directory).join(format!("media{index}.png")))
                    .unwrap();
            }
        }
    }

    #[test]
    fn volume_screen_draws_speaker_and_level() {
        use crate::system::VolumeStatus;
        let locale = crate::i18n::Locale::default();
        let status = |level, muted, available| VolumeStatus {
            level,
            muted,
            available,
            error: String::new(),
        };
        let dump = std::env::var_os("KEYCORUSTED_VOLUME_PNG");
        for (index, status) in [
            status(100, false, true),
            status(55, false, true),
            status(12, false, true),
            status(40, true, true),
            status(0, false, false),
        ]
        .iter()
        .enumerate()
        {
            let buffer = volume_buffer(status, &locale).unwrap();
            assert_eq!(buffer.len(), DISPLAY_BUFFER_SIZE);
            if let Some(directory) = &dump {
                image_buffer_preview(&buffer)
                    .unwrap()
                    .save(std::path::Path::new(directory).join(format!("volume{index}.png")))
                    .unwrap();
            }
        }
        let lit = |buffer: &[u8]| buffer.iter().map(|byte| byte.count_ones()).sum::<u32>();
        assert!(
            lit(&volume_buffer(&status(100, false, true), &locale).unwrap())
                > lit(&volume_buffer(&status(10, false, true), &locale).unwrap()),
            "a louder volume fills more of the bar"
        );
    }

    #[test]
    fn old_text_mode_opens_as_custom() {
        let empty = SplashConfig {
            mode: "text".into(),
            template: String::new(),
            ..SplashConfig::default()
        }
        .normalized();
        assert_eq!(empty.mode, SPLASH_MODE_CUSTOM);
        assert_eq!(empty.template, "{time}\n{date}");
        let kept = SplashConfig {
            mode: "text".into(),
            template: "{time_short}".into(),
            ..SplashConfig::default()
        }
        .normalized();
        assert_eq!(kept.template, "{time_short}");
    }

    #[test]
    fn centered_text_lines_are_centered() {
        let info = TimeInfo {
            time: "12:34:56".into(),
            time_short: "12:34".into(),
            date: "01.02.2026".into(),
            date_short: "01.02".into(),
            weekday: "Monday".into(),
            weekday_short: "Mon".into(),
            second: 56,
            month_short: "Feb".into(),
        };
        let lines = render_template("{time}\n{date}\n{weekday}", &info);
        assert_eq!(lines[0], "12:34:56");
        assert_eq!(lines[1], "01.02.2026");

        let lit = |buffer: &[u8], x: usize, y: usize| {
            buffer[x + (y / 8) * DISPLAY_WIDTH] & (1 << (y & 7)) != 0
        };
        let buffer = text_buffer(&lines, 15, "center", 2).unwrap();
        // Two 15 px lines fit; each is centered on its own.
        for rows in [0..16, 16..32] {
            let columns: Vec<usize> = (0..DISPLAY_WIDTH)
                .filter(|&x| rows.clone().any(|y| lit(&buffer, x, y)))
                .collect();
            let (left, right) = (columns[0], DISPLAY_WIDTH - 1 - columns[columns.len() - 1]);
            assert!(
                left.abs_diff(right) <= 3,
                "line not centered: {left} vs {right}"
            );
            assert!(left > 10, "line starts at the left edge");
        }
        // A smaller font fits the weekday as well.
        let small = text_buffer(&lines, 9, "center", 1).unwrap();
        assert!((24..32).any(|y| (0..DISPLAY_WIDTH).any(|x| lit(&small, x, y))));
    }

    #[test]
    fn clock_digits_fill_the_screen_and_the_bar_tracks_seconds() {
        let info = |second| TimeInfo {
            time: format!("21:49:{second:02}"),
            time_short: "21:49".into(),
            date: "19.12.2026".into(),
            date_short: "19/12".into(),
            weekday: "Saturday".into(),
            weekday_short: "Sat".into(),
            second,
            month_short: "Dec".into(),
        };
        let Ok(buffer) = clock_buffer(&info(29)) else {
            return; // No Windows fonts on this machine.
        };
        let lit = |x: usize, y: usize| buffer[x + (y / 8) * DISPLAY_WIDTH] & (1 << (y & 7)) != 0;
        let rows: Vec<usize> = (0..30)
            .filter(|&y| (0..DISPLAY_WIDTH).any(|x| lit(x, y)))
            .collect();
        let columns: Vec<usize> = (0..DISPLAY_WIDTH)
            .filter(|&x| (0..30).any(|y| lit(x, y)))
            .collect();
        assert!(
            rows.last().unwrap() - rows[0] >= 20,
            "digits too short: {rows:?}"
        );
        assert!(
            columns.last().unwrap() - columns[0] >= 90,
            "digits too narrow"
        );
        assert!(
            lit(63, 31) && !lit(64, 31),
            "half a minute fills half the bar"
        );
        if let Ok(path) = std::env::var("KEYCORUSTED_CLOCK_PREVIEW") {
            let mut preview = GrayImage::new(DISPLAY_WIDTH as u32 * 4, DISPLAY_HEIGHT as u32 * 4);
            for (x, y, pixel) in preview.enumerate_pixels_mut() {
                if lit(x as usize / 4, y as usize / 4) {
                    *pixel = Luma([255]);
                }
            }
            preview.save(path).unwrap();
        }
    }

    #[test]
    fn date_time_splash_shows_seconds() {
        let info = |second| TimeInfo {
            time: format!("21:49:{second:02}"),
            time_short: "21:49".into(),
            date: "19.12.2026".into(),
            date_short: "19/12".into(),
            weekday: "Środa".into(),
            weekday_short: "Śr".into(),
            second,
            month_short: "Gru".into(),
        };
        let config = |style: &str, blink_colon| SplashConfig {
            seconds_style: style.into(),
            blink_colon,
            ..SplashConfig::default()
        };
        let render = |second, style, blink| date_time_buffer(&info(second), &config(style, blink));
        let (Ok(even), Ok(odd)) = (render(42, "both", false), render(43, "both", false)) else {
            return; // No Windows fonts on this machine.
        };
        assert_eq!(even.len(), DISPLAY_BUFFER_SIZE);
        assert_ne!(even, odd, "the seconds change");
        let lit_count = |buffer: &[u8]| buffer.iter().map(|byte| byte.count_ones()).sum::<u32>();
        let both = lit_count(&even);
        let line = lit_count(&render(42, "line", false).unwrap());
        let dots = lit_count(&render(42, "dots", false).unwrap());
        assert!(line < both && dots < both && line != dots);
        let blinking = lit_count(&render(43, "both", true).unwrap());
        assert!(
            blinking < lit_count(&odd),
            "an odd second hides the blinking colon"
        );
        if std::env::var_os("KEYCORUSTED_SPLASH_ASCII").is_some() {
            for y in 0..DISPLAY_HEIGHT {
                let row: String = (0..DISPLAY_WIDTH)
                    .map(|x| {
                        if even[x + (y / 8) * DISPLAY_WIDTH] & (1 << (y & 7)) != 0 {
                            '#'
                        } else {
                            '.'
                        }
                    })
                    .collect();
                eprintln!("{row}");
            }
        }
    }

    #[test]
    fn buffers_use_the_512_byte_column_major_layout() {
        let image = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            128,
            32,
            image::Rgb([255, 255, 255]),
        ));
        let buffer = image_to_oled_buffer(&image, true).unwrap();
        assert_eq!(buffer.len(), DISPLAY_BUFFER_SIZE);
        assert!(buffer.iter().all(|value| *value == 0xff));
        let blank = text_buffer(&[], 12, "left", 2).unwrap();
        assert_eq!(blank.len(), DISPLAY_BUFFER_SIZE);
        assert!(blank.iter().all(|value| *value == 0));
    }
}
