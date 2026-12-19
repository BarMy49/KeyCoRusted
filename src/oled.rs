use std::time::Duration;

use image::{GrayImage, Luma};
use imageproc::{
    drawing::{draw_filled_rect_mut, draw_hollow_rect_mut, draw_line_segment_mut},
    rect::Rect,
};

use crate::{
    splash::{self, SplashConfig},
    system::{self, SystemSnapshot, VolumeStatus},
};

#[derive(Clone, Debug)]
pub enum Screen {
    Volume,
    Media,
    Splash(SplashConfig),
}

impl Screen {
    pub fn status_fields(&self) -> (bool, bool) {
        match self {
            Self::Volume => (true, false),
            Self::Media => (false, true),
            Self::Splash(config) => (
                config.mode == splash::SPLASH_MODE_DASHBOARD
                    || (config.mode == splash::SPLASH_MODE_CUSTOM
                        && ["{volume}", "{mute}"]
                            .iter()
                            .any(|key| config.template.contains(key))),
                config.mode == splash::SPLASH_MODE_MEDIA
                    || (config.mode == splash::SPLASH_MODE_CUSTOM
                        && ["{title}", "{artist}", "{playback}"]
                            .iter()
                            .any(|key| config.template.contains(key))),
            ),
        }
    }

    pub fn refresh_interval(&self) -> Duration {
        Duration::from_secs_f64(match self {
            Self::Splash(config) => config.interval,
            _ => 1.0,
        })
    }

    pub fn animated(&self) -> bool {
        matches!(self, Self::Media)
            || matches!(self, Self::Splash(config) if config.mode == splash::SPLASH_MODE_MEDIA)
    }

    pub fn render(
        &self,
        snapshot: &SystemSnapshot,
        buffer: Option<&[u8]>,
        elapsed: Duration,
    ) -> Result<Vec<u8>, String> {
        match self {
            Self::Volume => volume_buffer(&snapshot.volume),
            Self::Media => media_buffer(snapshot, elapsed),
            Self::Splash(config) => match config.mode.as_str() {
                splash::SPLASH_MODE_STATIC => buffer
                    .map(Vec::from)
                    .ok_or_else(|| "Import a splash image first".into()),
                splash::SPLASH_MODE_CLOCK => splash::clock_buffer(&splash::time_info()),
                splash::SPLASH_MODE_DATE_TIME => {
                    splash::date_time_buffer(&splash::time_info(), config)
                }
                splash::SPLASH_MODE_MEDIA => media_buffer(snapshot, elapsed),
                splash::SPLASH_MODE_DASHBOARD => dashboard_buffer(snapshot),
                splash::SPLASH_MODE_TEXT => splash::text_buffer(
                    &splash::clock_lines(&splash::time_info()),
                    config.font_size,
                    &config.alignment,
                    config.line_spacing,
                ),
                splash::SPLASH_MODE_CUSTOM => splash::text_buffer(
                    &splash::render_status_template(
                        &config.template,
                        &splash::time_info(),
                        snapshot,
                    ),
                    config.font_size,
                    &config.alignment,
                    config.line_spacing,
                ),
                _ => Err("Unknown splash view".into()),
            },
        }
    }
}

fn line(image: &mut GrayImage, start: (i32, i32), end: (i32, i32)) {
    draw_line_segment_mut(
        image,
        (start.0 as f32, start.1 as f32),
        (end.0 as f32, end.1 as f32),
        Luma([255]),
    );
}

fn speaker(image: &mut GrayImage, horizontal: i32, vertical: i32, muted: bool) {
    draw_filled_rect_mut(
        image,
        Rect::at(horizontal, vertical + 6).of_size(5, 7),
        Luma([255]),
    );
    for offset in 0..7 {
        line(
            image,
            (horizontal + 4 + offset, vertical + 6 - offset),
            (horizontal + 4 + offset, vertical + 12 + offset),
        );
    }
    if muted {
        line(
            image,
            (horizontal + 14, vertical + 5),
            (horizontal + 20, vertical + 13),
        );
        line(
            image,
            (horizontal + 20, vertical + 5),
            (horizontal + 14, vertical + 13),
        );
    } else {
        line(
            image,
            (horizontal + 14, vertical + 5),
            (horizontal + 16, vertical + 8),
        );
        line(
            image,
            (horizontal + 16, vertical + 8),
            (horizontal + 14, vertical + 12),
        );
        line(
            image,
            (horizontal + 18, vertical + 2),
            (horizontal + 21, vertical + 8),
        );
        line(
            image,
            (horizontal + 21, vertical + 8),
            (horizontal + 18, vertical + 16),
        );
    }
}

fn meter(image: &mut GrayImage, horizontal: i32, vertical: i32, width: u32, status: &VolumeStatus) {
    draw_hollow_rect_mut(
        image,
        Rect::at(horizontal, vertical).of_size(width, 6),
        Luma([255]),
    );
    if status.available && !status.muted {
        let filled = (width - 4) * status.level.min(100) / 100;
        if filled > 0 {
            draw_filled_rect_mut(
                image,
                Rect::at(horizontal + 2, vertical + 2).of_size(filled, 2),
                Luma([255]),
            );
        }
    }
}

pub fn volume_buffer(status: &VolumeStatus) -> Result<Vec<u8>, String> {
    let mut image = GrayImage::new(128, 32);
    speaker(&mut image, 3, 2, status.muted || !status.available);
    if status.available {
        splash::draw_label(
            &mut image,
            &format!("{}%", status.level.min(100)),
            36,
            0,
            23.0,
        )?;
        if status.muted {
            draw_mute_label(&mut image);
        }
        meter(&mut image, 36, 25, 90, status);
    } else {
        splash::draw_label(
            &mut image,
            if status.error.is_empty() {
                "LOADING"
            } else {
                "NO AUDIO"
            },
            32,
            3,
            15.0,
        )?;
        splash::draw_label(&mut image, "Master volume", 32, 22, 9.0)?;
    }
    Ok(splash::image_to_buffer(&image))
}

fn draw_mute_label(image: &mut GrayImage) {
    let glyphs = [
        [
            0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
        ],
        [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
    ];
    for (index, glyph) in glyphs.iter().enumerate() {
        for (row, bits) in glyph.iter().enumerate() {
            for column in 0..5 {
                if bits & (1 << (4 - column)) != 0 {
                    image.put_pixel(2 + index as u32 * 6 + column, 24 + row as u32, Luma([255]));
                }
            }
        }
    }
}

fn playback_icon(image: &mut GrayImage, label: &str) {
    match label {
        "PLAY" => {
            for offset in 0..13 {
                let half_height = (12 - offset) / 2;
                line(
                    image,
                    (5 + offset, 15 - half_height),
                    (5 + offset, 15 + half_height),
                );
            }
        }
        "PAUSE" => {
            draw_filled_rect_mut(image, Rect::at(4, 8).of_size(4, 15), Luma([255]));
            draw_filled_rect_mut(image, Rect::at(13, 8).of_size(4, 15), Luma([255]));
        }
        "STOP" | "CLOSED" => {
            draw_filled_rect_mut(image, Rect::at(4, 9).of_size(13, 13), Luma([255]))
        }
        _ => {
            line(image, (9, 8), (9, 22));
            line(image, (9, 8), (18, 6));
            line(image, (18, 6), (18, 19));
            draw_filled_rect_mut(image, Rect::at(4, 20).of_size(6, 4), Luma([255]));
            draw_filled_rect_mut(image, Rect::at(13, 17).of_size(6, 4), Luma([255]));
        }
    }
}

fn scroll_offset(overflow: u32, elapsed: Duration) -> i32 {
    if overflow == 0 {
        return 0;
    }
    let travel = f64::from(overflow) / 20.0;
    let phase = elapsed.as_secs_f64() % (travel + 2.0);
    ((phase - 1.0).max(0.0) * 20.0).min(f64::from(overflow)) as i32
}

fn media_buffer(snapshot: &SystemSnapshot, elapsed: Duration) -> Result<Vec<u8>, String> {
    let mut image = GrayImage::new(128, 32);
    let status = &snapshot.media;
    let playback = system::playback_label(&status.status);
    playback_icon(&mut image, &playback);
    let (title, artist) = if !status.available {
        (
            if status.error.is_empty() {
                "LOADING"
            } else {
                "UNAVAILABLE"
            }
            .into(),
            "Media session".into(),
        )
    } else if !system::media_has_track(status) {
        ("No media".into(), playback)
    } else {
        let (title, artist) = system::media_metadata(status);
        (title, if artist.is_empty() { playback } else { artist })
    };
    let font = splash::load_font(12, true)?;
    let overflow = splash::text_width(&title, &font, 12.0).saturating_sub(100);
    let mut text_area = GrayImage::new(100, 32);
    splash::draw_label(
        &mut text_area,
        &title,
        -scroll_offset(overflow, elapsed),
        1,
        12.0,
    )?;
    let artist = splash::fit_text(&artist, &font, 10.0, 100);
    splash::draw_label(&mut text_area, &artist, 0, 20, 10.0)?;
    image::imageops::replace(&mut image, &text_area, 27, 0);
    Ok(splash::image_to_buffer(&image))
}

fn dashboard_buffer(snapshot: &SystemSnapshot) -> Result<Vec<u8>, String> {
    let mut image = GrayImage::new(128, 32);
    let info = splash::time_info();
    splash::draw_label(&mut image, &info.time_short, 0, 0, 22.0)?;
    splash::draw_label(&mut image, &info.date, 0, 23, 9.0)?;
    line(&mut image, (65, 2), (65, 29));
    speaker(
        &mut image,
        70,
        0,
        snapshot.volume.muted || !snapshot.volume.available,
    );
    let level = if snapshot.volume.available {
        format!("{}%", snapshot.volume.level.min(100))
    } else {
        "?".into()
    };
    splash::draw_label(&mut image, &level, 94, 5, 11.0)?;
    meter(&mut image, 70, 25, 56, &snapshot.volume);
    Ok(splash::image_to_buffer(&image))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn muted_label_has_a_complete_t_and_fits_below_the_speaker() {
        let buffer = volume_buffer(&VolumeStatus {
            level: 55,
            available: true,
            muted: true,
            ..VolumeStatus::default()
        })
        .unwrap();
        let image = splash::buffer_to_image(&buffer).unwrap();
        for horizontal in 14..=18 {
            assert_eq!(image.get_pixel(horizontal, 24)[0], 255);
        }
        for vertical in 25..=30 {
            assert_eq!(image.get_pixel(16, vertical)[0], 255);
        }
        for horizontal in 2..=24 {
            assert_eq!(image.get_pixel(horizontal, 31)[0], 0);
        }
    }

    #[test]
    fn icons_and_meters_are_binary_before_packing() {
        let mut image = GrayImage::new(128, 32);
        for muted in [false, true] {
            speaker(&mut image, 0, 0, muted);
            meter(
                &mut image,
                36,
                25,
                90,
                &VolumeStatus {
                    level: 55,
                    muted,
                    available: true,
                    ..VolumeStatus::default()
                },
            );
            draw_mute_label(&mut image);
            assert!(image.pixels().all(|pixel| matches!(pixel[0], 0 | 255)));
        }
        for status in ["PLAY", "PAUSE", "STOP", "CLOSED", "LOAD", ""] {
            let mut image = GrayImage::new(128, 32);
            playback_icon(&mut image, status);
            assert!(image.pixels().any(|pixel| pixel[0] == 255));
            assert!(image.pixels().all(|pixel| matches!(pixel[0], 0 | 255)));
        }
    }

    #[test]
    fn all_splash_modes_render_with_the_existing_bitmap_contract() {
        let mut snapshot = SystemSnapshot {
            volume: VolumeStatus {
                level: 67,
                available: true,
                ..VolumeStatus::default()
            },
            media: system::MediaStatus {
                title: "Midnight City".into(),
                artist: "M83".into(),
                status: "Playing".into(),
                available: true,
                ..system::MediaStatus::default()
            },
        };
        let mut buffers = vec![volume_buffer(&snapshot.volume).unwrap()];
        snapshot.volume.muted = true;
        buffers.push(volume_buffer(&snapshot.volume).unwrap());
        snapshot.volume.muted = false;
        for mode in splash::SPLASH_MODES {
            let config = SplashConfig {
                mode: (*mode).into(),
                template: "{time_short} | {volume}% {mute}".into(),
                ..SplashConfig::default()
            };
            let screen = Screen::Splash(config);
            let buffer = screen
                .render(&snapshot, Some(&[0x55; 512]), Duration::ZERO)
                .unwrap();
            assert_eq!(buffer.len(), 512);
            assert!(crate::protocol::build_display_image(&buffer).is_ok());
            buffers.push(buffer);
        }
        snapshot.media.status = "Paused".into();
        buffers.push(media_buffer(&snapshot, Duration::ZERO).unwrap());
        snapshot.media.status = "Stopped".into();
        snapshot.media.title.clear();
        snapshot.media.artist.clear();
        buffers.push(media_buffer(&snapshot, Duration::ZERO).unwrap());
        buffers.push(
            volume_buffer(&VolumeStatus {
                error: "Missing device".into(),
                ..VolumeStatus::default()
            })
            .unwrap(),
        );
        for buffer in &buffers {
            assert_eq!(buffer.len(), 512);
            let decoded = splash::buffer_to_image(buffer).unwrap();
            assert!(decoded.pixels().all(|pixel| matches!(pixel[0], 0 | 255)));
            assert_eq!(&splash::image_to_buffer(&decoded), buffer);
            assert!(
                splash::image_buffer_preview(buffer)
                    .unwrap()
                    .pixels()
                    .all(|pixel| pixel[3] == 255
                        && pixel[0] == pixel[1]
                        && pixel[1] == pixel[2]
                        && matches!(pixel[0], 0 | 255))
            );
        }
        if let Some(path) = std::env::var_os("KEYCORUSTED_OLED_GALLERY") {
            let mut gallery = GrayImage::from_pixel(128, buffers.len() as u32 * 40, Luma([36]));
            for (index, buffer) in buffers.iter().enumerate() {
                image::imageops::replace(
                    &mut gallery,
                    &splash::buffer_to_image(buffer).unwrap(),
                    0,
                    (index * 40) as i64,
                );
            }
            image::imageops::resize(
                &gallery,
                768,
                gallery.height() * 6,
                image::imageops::FilterType::Nearest,
            )
            .save(path)
            .unwrap();
        }
    }

    #[test]
    fn graphical_volume_bounds_and_mute_are_distinct() {
        let mut status = VolumeStatus {
            available: true,
            ..VolumeStatus::default()
        };
        let empty = volume_buffer(&status).unwrap();
        status.level = 50;
        let half = volume_buffer(&status).unwrap();
        status.level = 100;
        let full = volume_buffer(&status).unwrap();
        assert_ne!(empty, half);
        assert_ne!(half, full);
        status.level = 200;
        assert_eq!(full, volume_buffer(&status).unwrap());
        status.muted = true;
        let muted = volume_buffer(&status).unwrap();
        assert_ne!(full, muted);
        for buffer in [
            empty,
            half,
            full,
            muted,
            volume_buffer(&VolumeStatus::default()).unwrap(),
        ] {
            assert_eq!(buffer.len(), 512);
        }
    }

    #[test]
    fn marquee_pauses_at_both_ends_and_repeats() {
        for (milliseconds, expected) in [
            (0, 0),
            (900, 0),
            (1500, 10),
            (2000, 20),
            (2900, 20),
            (3000, 0),
        ] {
            assert_eq!(
                scroll_offset(20, Duration::from_millis(milliseconds)),
                expected
            );
        }
        assert_eq!(scroll_offset(0, Duration::from_secs(100)), 0);
    }

    #[test]
    fn media_icons_and_scrolling_do_not_overwrite_each_other() {
        let mut snapshot = SystemSnapshot::default();
        snapshot.media.available = true;
        snapshot.media.title = "A very long title that needs scrolling across the OLED".into();
        snapshot.media.artist = "An artist".into();
        snapshot.media.status = "Playing".into();
        let start = media_buffer(&snapshot, Duration::ZERO).unwrap();
        let scrolled = media_buffer(&snapshot, Duration::from_secs(3)).unwrap();
        assert_ne!(start, scrolled);
        for page in 0..4 {
            assert_eq!(
                &start[page * 128..page * 128 + 27],
                &scrolled[page * 128..page * 128 + 27]
            );
        }
        for state in ["Paused", "Stopped", "Closed", "Changing", ""] {
            snapshot.media.status = state.into();
            assert_ne!(start, media_buffer(&snapshot, Duration::ZERO).unwrap());
        }
        snapshot.media.title.clear();
        snapshot.media.artist.clear();
        assert_eq!(media_buffer(&snapshot, Duration::ZERO).unwrap().len(), 512);
    }
}
