use crate::i18n::Locale;
#[cfg(windows)]
use std::thread;
use std::{
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use unicode_normalization::UnicodeNormalization;

const MEDIA_CACHE_AGE: Duration = Duration::from_secs(8);

#[derive(Clone, Debug, Default)]
pub struct VolumeStatus {
    pub level: u32,
    pub muted: bool,
    pub available: bool,
    pub error: String,
}

#[derive(Clone, Debug, Default)]
pub struct MediaStatus {
    pub title: String,
    pub artist: String,
    pub status: String,
    pub available: bool,
    pub error: String,
}

static MEDIA_CACHE: OnceLock<Mutex<Option<(Instant, MediaStatus)>>> = OnceLock::new();

pub fn volume_status() -> VolumeStatus {
    #[cfg(windows)]
    {
        windows_volume_status().unwrap_or_else(|error| VolumeStatus {
            error: error.to_string(),
            ..VolumeStatus::default()
        })
    }
    #[cfg(not(windows))]
    VolumeStatus {
        error: "volume status is only implemented for Windows".into(),
        ..VolumeStatus::default()
    }
}

pub fn media_status() -> MediaStatus {
    #[cfg(windows)]
    {
        windows_media_status_with_timeout()
    }
    #[cfg(not(windows))]
    MediaStatus {
        error: "media status is only implemented for Windows".into(),
        ..MediaStatus::default()
    }
}

pub fn volume_display_lines(status: &VolumeStatus, locale: &Locale) -> Vec<String> {
    if !status.available {
        return vec![
            locale.text("volume").into(),
            locale.text("unavailable").into(),
            status.error.chars().take(16).collect(),
        ];
    }
    let filled = ((status.level as f64 / 10.0).round_ties_even() as usize).min(10);
    vec![
        locale.text("volume").into(),
        format!("[{}{}]", "#".repeat(filled), "-".repeat(10 - filled)),
        if status.muted {
            locale.text("muted").into()
        } else {
            format!("{}%", status.level)
        },
    ]
}

pub fn media_display_lines(status: &MediaStatus, locale: &Locale) -> Vec<String> {
    if !status.available {
        return vec![
            locale.text("media").into(),
            locale.text("unavailable").into(),
            status.error.chars().take(16).collect(),
        ];
    }
    if !media_has_track(status) {
        return vec![
            format!(
                "{} {}",
                locale.text("media"),
                playback_label(&status.status, locale)
            )
            .trim()
            .chars()
            .take(16)
            .collect(),
            locale.text("no_media").into(),
        ];
    }
    let (title, artist) = media_track(status, locale);
    let mut lines = vec![
        format!(
            "{} {}",
            locale.text("media"),
            playback_label(&status.status, locale)
        )
        .trim()
        .chars()
        .take(16)
        .collect(),
    ];
    if !title.is_empty() {
        lines.push(oled_line(&title));
    }
    if !artist.is_empty() {
        lines.push(oled_line(&artist));
    }
    lines.truncate(4);
    lines
}

/// The title and artist of the playing track, split out of a "Artist - Title" title when
/// the player gives no artist.
fn media_track(status: &MediaStatus, locale: &Locale) -> (String, String) {
    let no_title = || locale.text("no_title").to_owned();
    let title = clean_media_text(&status.title);
    let artist = clean_media_text(&status.artist);
    if !artist.is_empty() {
        (if title.is_empty() { no_title() } else { title }, artist)
    } else if let Some((left, right)) = [" - ", " – ", " — ", " | "]
        .iter()
        .find_map(|separator| {
            title
                .split_once(separator)
                .map(|(left, right)| (left.trim().to_owned(), right.trim().to_owned()))
        })
        .filter(|(left, right)| !left.is_empty() && !right.is_empty())
    {
        (right, left)
    } else {
        (
            if title.is_empty() { no_title() } else { title },
            String::new(),
        )
    }
}

/// The playback symbol drawn on the media screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaIcon {
    Play,
    Pause,
    Stop,
    /// A music note, crossed out: nothing is playing or media is unavailable.
    Nothing,
}

/// What the media screen shows: a playback icon, the title and the artist (or a status).
#[derive(Clone, Debug, PartialEq)]
pub struct MediaScreen {
    pub icon: MediaIcon,
    pub title: String,
    pub detail: String,
}

pub fn media_screen(status: &MediaStatus, locale: &Locale) -> MediaScreen {
    if !status.available {
        return MediaScreen {
            icon: MediaIcon::Nothing,
            title: locale.text("media").into(),
            detail: locale.text("unavailable").into(),
        };
    }
    if !media_has_track(status) {
        return MediaScreen {
            icon: MediaIcon::Nothing,
            title: locale.text("no_media").to_uppercase(),
            detail: locale.text("nothing_playing").into(),
        };
    }
    let (title, artist) = media_track(status, locale);
    let icon = match playback_label(&status.status, locale).as_str() {
        label if label == locale.text("play") => MediaIcon::Play,
        label if label == locale.text("pause") => MediaIcon::Pause,
        _ => MediaIcon::Stop,
    };
    MediaScreen {
        icon,
        title,
        detail: artist,
    }
}

pub fn media_has_track(status: &MediaStatus) -> bool {
    if !status.available {
        return false;
    }
    let title = clean_media_text(&status.title).to_ascii_lowercase();
    let artist = clean_media_text(&status.artist).to_ascii_lowercase();
    !matches!(title.as_str(), "" | "no session" | "no title") || !artist.is_empty()
}

fn clean_media_text(value: &str) -> String {
    value
        .nfkd()
        .filter(|character| character.is_ascii())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn oled_line(value: &str) -> String {
    let cleaned = clean_media_text(value);
    if cleaned.chars().count() <= 16 {
        cleaned
    } else {
        format!("{}.", cleaned.chars().take(15).collect::<String>())
    }
}

fn playback_label(value: &str, locale: &Locale) -> String {
    let value = value.trim();
    // Accept "Playing", "PlaybackStatus.Playing", "4" and "...PlaybackStatus(4)".
    let value = match value
        .strip_suffix(')')
        .and_then(|rest| rest.rsplit_once('('))
    {
        Some((_, number)) => number,
        None => value.rsplit('.').next().unwrap_or(""),
    };
    match value.to_ascii_lowercase().as_str() {
        "0" | "closed" => locale.text("closed").into(),
        "1" | "opened" => locale.text("open").into(),
        "2" | "changing" => locale.text("loading").into(),
        "3" | "stopped" => locale.text("stop").into(),
        "4" | "playing" => locale.text("play").into(),
        "5" | "paused" => locale.text("pause").into(),
        value => value.to_ascii_uppercase().chars().take(8).collect(),
    }
}

#[cfg(windows)]
struct ComUninitializer(bool);

#[cfg(windows)]
impl Drop for ComUninitializer {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
    }
}

#[cfg(windows)]
fn initialize_com() -> ComUninitializer {
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
    ComUninitializer(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() })
}

#[cfg(windows)]
fn windows_volume_status() -> windows::core::Result<VolumeStatus> {
    use windows::Win32::Media::Audio::{
        Endpoints::IAudioEndpointVolume, IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
    };
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};

    let _com = initialize_com();
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
        let level = ((volume.GetMasterVolumeLevelScalar()? as f64) * 100.0)
            .round_ties_even()
            .clamp(0.0, 100.0) as u32;
        let muted = volume.GetMute()?.as_bool();
        Ok(VolumeStatus {
            level,
            muted,
            available: true,
            error: String::new(),
        })
    }
}

#[cfg(windows)]
fn windows_media_status_with_timeout() -> MediaStatus {
    match windows_media_status_with_retry(Instant::now() + Duration::from_millis(2200)) {
        Ok(status) => status,
        Err(error) => MediaStatus {
            error: error.to_string(),
            ..MediaStatus::default()
        },
    }
}

#[cfg(windows)]
fn windows_media_status_with_retry(deadline: Instant) -> windows::core::Result<MediaStatus> {
    let mut last_status = MediaStatus {
        title: "No session".into(),
        status: "Stopped".into(),
        available: true,
        ..MediaStatus::default()
    };

    for attempt in 0..7 {
        last_status = windows_media_status_once(deadline)?;
        if media_has_track(&last_status) {
            cache_media_status(&last_status);
            return Ok(last_status);
        }
        if attempt >= 2
            && let Some(cached) = cached_media_status()
        {
            return Ok(cached);
        }
        if attempt < 6 {
            thread::sleep(
                Duration::from_millis(200).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }

    Ok(cached_media_status().unwrap_or(last_status))
}

fn cache_media_status(status: &MediaStatus) {
    if media_has_track(status)
        && let Ok(mut cache) = MEDIA_CACHE.get_or_init(|| Mutex::new(None)).lock()
    {
        *cache = Some((Instant::now(), status.clone()));
    }
}

fn cached_media_status() -> Option<MediaStatus> {
    MEDIA_CACHE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()?
        .as_ref()
        .filter(|(timestamp, _)| timestamp.elapsed() <= MEDIA_CACHE_AGE)
        .map(|(_, status)| status.clone())
}

#[cfg(windows)]
fn windows_media_status_once(deadline: Instant) -> windows::core::Result<MediaStatus> {
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager as SessionManager;

    let _com = initialize_com();
    let manager = wait_operation(SessionManager::RequestAsync()?, deadline)?;
    let Some(session) = optional_media_session(manager.GetCurrentSession())? else {
        return Ok(MediaStatus {
            title: "No session".into(),
            status: "Stopped".into(),
            available: true,
            ..MediaStatus::default()
        });
    };
    let properties = wait_operation(session.TryGetMediaPropertiesAsync()?, deadline)?;
    let playback = session.GetPlaybackInfo()?.PlaybackStatus()?;
    // The Debug form of this enum is "GlobalSystemMediaTransportControlsSessionPlaybackStatus(4)",
    // which no label matches, so store the state name instead.
    let status = match playback.0 {
        0 => "Closed",
        1 => "Opened",
        2 => "Changing",
        3 => "Stopped",
        4 => "Playing",
        5 => "Paused",
        _ => "",
    }
    .to_owned();
    Ok(MediaStatus {
        title: properties.Title()?.to_string(),
        artist: properties.Artist()?.to_string(),
        status,
        available: true,
        error: String::new(),
    })
}

#[cfg(windows)]
fn optional_media_session<Session>(
    result: windows::core::Result<Session>,
) -> windows::core::Result<Option<Session>> {
    match result {
        Ok(session) => Ok(Some(session)),
        Err(error) if matches!(error.code().0 as u32, 0 | 0x80004003) => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(windows)]
fn wait_operation<Output: windows::core::RuntimeType>(
    operation: windows_future::IAsyncOperation<Output>,
    deadline: Instant,
) -> windows::core::Result<Output> {
    while operation.Status()? == windows_future::AsyncStatus::Started {
        if Instant::now() >= deadline {
            let _ = operation.Cancel();
            return Err(windows::core::Error::new(
                windows::core::HRESULT(0x800705B4u32 as i32),
                "Media status timed out",
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }
    operation.GetResults()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn empty_media_session_is_not_reported_as_a_success_error() {
        use windows::core::{Error, HRESULT};
        assert_eq!(
            optional_media_session::<u32>(Err(Error::empty())).unwrap(),
            None
        );
        assert_eq!(
            optional_media_session::<u32>(Err(Error::from_hresult(HRESULT(0x80004003u32 as i32))))
                .unwrap(),
            None
        );
        assert!(
            optional_media_session::<u32>(Err(Error::from_hresult(HRESULT(0x80070005u32 as i32))))
                .is_err()
        );
        assert_eq!(optional_media_session(Ok(7)).unwrap(), Some(7));
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "Reads the current Windows audio and media services"]
    fn native_windows_status_queries() {
        let start = Instant::now();
        let volume = volume_status();
        let media = media_status();
        println!(
            "native status: volume_available={} volume_error={:?} media_available={} media_error={:?} elapsed_ms={}",
            volume.available,
            volume.error,
            media.available,
            media.error,
            start.elapsed().as_millis()
        );
        assert!(volume.level <= 100);
        assert!(volume.available || !volume.error.is_empty());
        assert!(media.available || !media.error.is_empty());
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn volume_and_media_lines_match_oled_limits() {
        assert_eq!(
            volume_display_lines(
                &VolumeStatus {
                    level: 55,
                    muted: false,
                    available: true,
                    error: String::new()
                },
                &Locale::default()
            ),
            vec!["VOLUME", "[######----]", "55%"]
        );
        assert_eq!(
            volume_display_lines(
                &VolumeStatus {
                    level: 45,
                    muted: false,
                    available: true,
                    error: String::new()
                },
                &Locale::default()
            )[1],
            "[####------]"
        );
        let media = MediaStatus {
            title: "Artist - A Very Long Song Title".into(),
            status: "Playing".into(),
            available: true,
            ..MediaStatus::default()
        };
        assert_eq!(
            media_display_lines(&media, &Locale::default()),
            vec!["MEDIA PLAY", "A Very Long Son.", "Artist"]
        );
    }

    #[test]
    fn unavailable_system_status_is_explicit() {
        assert_eq!(
            volume_display_lines(
                &VolumeStatus {
                    error: "device missing".into(),
                    ..VolumeStatus::default()
                },
                &Locale::default()
            )[1],
            "UNAVAILABLE"
        );
    }

    #[test]
    fn playing_media_shows_the_play_icon() {
        let locale = Locale::default();
        for (state, icon) in [
            ("Playing", MediaIcon::Play),
            (
                "GlobalSystemMediaTransportControlsSessionPlaybackStatus(4)",
                MediaIcon::Play,
            ),
            ("Paused", MediaIcon::Pause),
            ("5", MediaIcon::Pause),
            ("Stopped", MediaIcon::Stop),
        ] {
            let status = MediaStatus {
                title: "Song".into(),
                artist: "Band".into(),
                status: state.into(),
                available: true,
                error: String::new(),
            };
            assert_eq!(media_screen(&status, &locale).icon, icon, "{state}");
        }
    }

    #[test]
    fn media_text_is_normalized_to_ascii() {
        assert_eq!(clean_media_text("Beyoncé – déjà vu"), "Beyonce deja vu");
    }
}
