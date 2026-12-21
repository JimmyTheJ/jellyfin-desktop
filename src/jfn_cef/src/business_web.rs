// JfnCefLayer is an opaque internal handle; callers within this crate
// pass it back unchanged. Marking each consumer unsafe would cascade
// without adding type safety, so the lint is suppressed module-wide.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

//! WebBrowser business logic.
//!
//! Routes the ~20 jellyfin-web IPC names to mpv, settings, theme color,
//! and the playback coordinator. The web layer's exec_js sink for the
//! playback coordinator is exposed as [`jfn_web_exec_js`] for boot wiring.

use cef::{ImplListValue, ListValue};
use parking_lot::Mutex;
use serde_json::Value;
use std::ffi::c_char;
use std::os::raw::c_void;
use std::sync::Arc;

use crate::browsers::{jfn_browsers_active, jfn_browsers_set_active};
use crate::business_common::{apply_setting_value, js_cstr_or_warn, reject_double_init};
use crate::client::{Inner, JfnCefLayer, jfn_cef_layer_inner, jfn_cef_layer_set_name};
use crate::ipc::{BrowserMessage, list_int, list_opt_string, list_string};
use jfn_color::jfn_cef_parse_color;
use jfn_color::theme::{jfn_theme_color_on_color, jfn_theme_color_set_video_mode};
use jfn_mpv::api::{
    jfn_mpv_audio_add, jfn_mpv_load_file, jfn_mpv_pause, jfn_mpv_play, jfn_mpv_seek_absolute,
    jfn_mpv_set_aspect_mode, jfn_mpv_set_audio_delay, jfn_mpv_set_audio_filters,
    jfn_mpv_set_audio_spdif, jfn_mpv_set_audio_track, jfn_mpv_set_muted, jfn_mpv_set_speed,
    jfn_mpv_set_subtitle_delay, jfn_mpv_set_subtitle_track, jfn_mpv_set_volume, jfn_mpv_stop,
    jfn_mpv_sub_add,
};
use jfn_mpv::boot::jfn_mpv_handle_get;
use jfn_playback::ingest_driver::jfn_playback_fullscreen;
use jfn_playback::shutdown::jfn_shutdown_initiate;
use jfn_playback::{Input as PbInput, MediaType as PbMediaType, post as pb_post};

use jfn_mpv::api::JfnMpvLoadOptions;

// MediaType matching jfn-playback's enum: Unknown=0, Audio=1, Video=2.
const MT_UNKNOWN: u8 = 0;
const MT_AUDIO: u8 = 1;
const MT_VIDEO: u8 = 2;

#[derive(Default)]
struct MediaMetadata {
    id: String,
    title: String,
    artist: String,
    album: String,
    track_number: i32,
    duration_us: i64,
    media_type: u8,
    /// Server-measured loudness gain in dB (EBU R128 → −18 LUFS reference),
    /// when the library's loudness scan has run for this item. `None` means
    /// no measurement is available and the real-time preset is used instead.
    normalization_gain: Option<f64>,
}

struct WebState {
    layer: Arc<Inner>,
    was_fullscreen_before_osd: bool,
    playback_audio: Option<PlaybackAudio>,
}

static INSTANCE: Mutex<Option<WebState>> = Mutex::new(None);

pub fn jfn_web_init(layer: *mut JfnCefLayer) {
    if layer.is_null() {
        return;
    }
    // Reject double-init: prior INSTANCE would be silently overwritten and
    // its `was_fullscreen_before_osd` state lost.
    if reject_double_init(&INSTANCE.lock(), "jfn_web_init") {
        return;
    }

    let name = c"web";
    unsafe { jfn_cef_layer_set_name(layer, name.as_ptr()) };

    let inner = unsafe { jfn_cef_layer_inner(layer) };
    install_handlers(layer, Arc::clone(&inner));

    *INSTANCE.lock() = Some(WebState {
        layer: inner,
        was_fullscreen_before_osd: false,
        playback_audio: None,
    });
}

/// Execute JS in the main web layer. Called by the playback browser sink.
///
/// # Safety
/// `js_utf8` must be a NUL-terminated UTF-8 pointer, or null.
pub unsafe fn jfn_web_exec_js(js_utf8: *const c_char) {
    if js_utf8.is_null() {
        return;
    }
    // Clone the Arc<Inner> out under lock then release the lock before the
    // CEF call. The Arc keeps Inner alive across the call even if the layer
    // is closed mid-way; no TOCTOU window between lock-drop and use.
    let inner = match INSTANCE.lock().as_ref() {
        Some(s) => Arc::clone(&s.layer),
        None => return,
    };
    let js = unsafe { std::ffi::CStr::from_ptr(js_utf8) }.to_string_lossy();
    inner.exec_js(&js);
}

fn install_handlers(layer: *mut JfnCefLayer, inner_for_created: Arc<Inner>) {
    let l = unsafe { &*layer };

    l.set_created_callback_rust(Some(Box::new(move |_b: *mut c_void| {
        // Main browser takes input only if no other layer has already
        // claimed it (e.g. the server-selection overlay).
        if jfn_browsers_active().is_null() {
            let p = inner_for_created.layer_ptr();
            if !p.is_null() {
                jfn_browsers_set_active(p);
            }
        }
    })));

    l.set_message_handler_rust(Some(Box::new(handle_message)));

    // BeforeClose: clear INSTANCE so any post-close jfn_web_exec_js becomes
    // a no-op instead of touching a torn-down layer.
    l.set_before_close_callback_rust(Some(Box::new(|| {
        *INSTANCE.lock() = None;
    })));

    l.set_context_menu_builder_rust(Some(crate::app_menu::build_closure()));
    l.set_context_menu_dispatcher_rust(Some(crate::app_menu::dispatch_closure()));
}

fn parse_metadata_json(json: &str) -> MediaMetadata {
    let mut out = MediaMetadata::default();
    let Ok(v) = serde_json::from_str::<Value>(json) else {
        return out;
    };
    let Value::Object(d) = v else { return out };

    let get_str = |k: &str| d.get(k).and_then(Value::as_str).unwrap_or("").to_string();

    out.id = get_str("Id");
    out.title = get_str("Name");
    out.artist = get_str("SeriesName");
    if out.artist.is_empty()
        && let Some(arr) = d.get("Artists").and_then(Value::as_array)
        && let Some(first) = arr.first().and_then(Value::as_str)
    {
        out.artist = first.to_string();
    }
    out.album = get_str("SeasonName");
    if out.album.is_empty() {
        out.album = get_str("Album");
    }
    if let Some(n) = d.get("IndexNumber").and_then(Value::as_i64) {
        out.track_number = n as i32;
    }
    if let Some(t) = d.get("RunTimeTicks") {
        let ticks = t
            .as_f64()
            .or_else(|| t.as_i64().map(|n| n as f64))
            .unwrap_or(0.0);
        out.duration_us = ticks as i64 / 10;
    }
    out.media_type = match get_str("Type").as_str() {
        "Audio" => MT_AUDIO,
        "Movie" | "Episode" | "Video" | "MusicVideo" => MT_VIDEO,
        _ => MT_UNKNOWN,
    };
    out.normalization_gain = parse_normalization_gain_db(&d);
    out
}

fn json_number(v: Option<&Value>) -> Option<f64> {
    v.and_then(|g| g.as_f64().or_else(|| g.as_i64().map(|n| n as f64)))
}

/// Server DTO field `NormalizationGain` is already `−18 − LUFS` (ReplayGain 2
/// reference). If only raw `LUFS` is present, convert here.
fn parse_normalization_gain_db(d: &serde_json::Map<String, Value>) -> Option<f64> {
    json_number(d.get("NormalizationGain"))
        .or_else(|| json_number(d.get("LUFS")).map(|lufs| -18.0 - lufs))
}

/// mpv `af` chain matching the Jellyfin server's `AudioCompressionFilter.NightFilter`.
/// Used when night mode is on and the stream URL was not built with that mode,
/// so the compressor never ran on the server.
const LOCAL_NIGHT_AF: &str = "lavfi=[acompressor=threshold=0.125:ratio=4:attack=20:release=250:makeup=2:knee=4:link=average:detection=rms,alimiter=limit=0.89:attack=5:level=0]";
// The legacy desktop normalization preset also promises dynamic compression.
// A measured static gain would remove that compression entirely.
const LEGACY_NIGHT_PRESET: &str = "lavfi=[loudnorm=I=-18:TP=-1.5:LRA=11,acompressor=threshold=0.063:ratio=8:attack=200:release=1000:makeup=3.16]";

/// `AudioCompression=Night` on the playback URL means the server already
/// encoded the night-mode compressor into the stream.
fn server_applied_night_mode(url: &str) -> bool {
    let Some((_, query)) = url.split_once('?') else {
        return false;
    };
    query.split('&').any(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        key.eq_ignore_ascii_case("AudioCompression") && value.eq_ignore_ascii_case("Night")
    })
}

/// Filter string to write to mpv `af` before loadfile.
///
/// Night mode requested locally, but missing from the URL, replaces the
/// normalization preset: both write `af`, and the server's night filter is
/// the processing the user asked for. When the server already applied night
/// mode, the local normalization preset still runs on the encoded result.
fn audio_filter_for_playback(
    night_requested: bool,
    server_night: bool,
    preset: &str,
    gain_db: Option<f64>,
) -> String {
    if night_requested && !server_night {
        return LOCAL_NIGHT_AF.to_string();
    }
    if preset.is_empty() {
        return String::new();
    }
    if preset == LEGACY_NIGHT_PRESET {
        return preset.to_string();
    }
    match gain_db {
        Some(g) => format!("volume={g:.3}dB"),
        None => preset.to_string(),
    }
}

/// Bitstream passthrough skips audio filters. Restore the saved codec list
/// when local audio processing is disabled again.
fn sync_spdif_for_audio_filter(filter_active: bool) {
    static ACTIVE: Mutex<bool> = Mutex::new(false);
    let mut active = ACTIVE.lock();
    if *active == filter_active {
        return;
    }
    *active = filter_active;
    let codecs = if filter_active {
        String::new()
    } else {
        jfn_config::audio_passthrough()
    };
    jfn_mpv_set_audio_spdif(&codecs);
}

#[derive(Clone, Copy)]
struct PlaybackAudio {
    server_night: bool,
    gain_db: Option<f64>,
}

/// Apply (or clear) audio processing for the incoming or currently playing
/// stream. mpv applies these property writes on its core thread.
fn apply_playback_audio(audio: PlaybackAudio) {
    let PlaybackAudio {
        server_night,
        gain_db,
    } = audio;
    let night_requested = jfn_config::audio_compression() == "Night";
    let local_night = night_requested && !server_night;

    let preset = jfn_config::audio_normalization();
    let af = audio_filter_for_playback(night_requested, server_night, &preset, gain_db);
    sync_spdif_for_audio_filter(!af.is_empty());
    if local_night {
        jfn_logging::log(
            jfn_logging::CATEGORY_CEF,
            jfn_logging::LEVEL_INFO,
            "playerLoad: night mode requested but the stream URL has no AudioCompression=Night; applying the compressor locally",
        );
    } else if server_night {
        jfn_logging::log(
            jfn_logging::CATEGORY_CEF,
            jfn_logging::LEVEL_INFO,
            "playerLoad: server encoded night-mode audio compression",
        );
    }
    if !local_night
        && let Some(g) = gain_db.filter(|_| !preset.is_empty() && preset != LEGACY_NIGHT_PRESET)
    {
        jfn_logging::log(
            jfn_logging::CATEGORY_CEF,
            jfn_logging::LEVEL_INFO,
            &format!("playerLoad: applying static gain {g:.3} dB from server LUFS data"),
        );
    }
    jfn_mpv_set_audio_filters(&af);
}

fn media_type_to_pb(t: u8) -> PbMediaType {
    match t {
        MT_AUDIO => PbMediaType::Audio,
        MT_VIDEO => PbMediaType::Video,
        _ => PbMediaType::Unknown,
    }
}

fn post_metadata(meta: &MediaMetadata) {
    pb_post(PbInput::Metadata(jfn_playback::MediaMetadata {
        id: meta.id.clone(),
        title: meta.title.clone(),
        artist: meta.artist.clone(),
        album: meta.album.clone(),
        track_number: meta.track_number,
        duration_us: meta.duration_us,
        art_url: String::new(),
        art_data_uri: String::new(),
        media_type: media_type_to_pb(meta.media_type),
    }));
}

fn handle_player_load(args: &ListValue) {
    let url = list_string(args, 0);
    let start_ms = if args.size() > 1 {
        list_int(args, 1)
    } else {
        0
    };
    let video_idx = list_int(args, 2) as i64;
    let audio_idx = list_int(args, 3) as i64;
    let sub_idx = list_int(args, 4) as i64;
    let metadata_json = if args.size() > 5 {
        list_string(args, 5)
    } else {
        String::new()
    };
    let external_audio_url = if args.size() > 6 {
        list_string(args, 6)
    } else {
        String::new()
    };
    let external_sub_url = if args.size() > 7 {
        list_string(args, 7)
    } else {
        String::new()
    };
    let is_infinite_stream = if args.size() > 8 {
        args.bool(8) != 0
    } else {
        false
    };
    jfn_logging::log(
        jfn_logging::CATEGORY_CEF,
        jfn_logging::LEVEL_INFO,
        &format!(
            "playerLoad: video={video_idx} audio={audio_idx} sub={sub_idx} \
             start={start_ms}ms infinite={is_infinite_stream} \
             extAudio={external_audio_url} extSub={external_sub_url} url={url}"
        ),
    );

    let meta = if metadata_json.is_empty() {
        MediaMetadata::default()
    } else {
        parse_metadata_json(&metadata_json)
    };

    // Atomic pre-load posts so MPRIS/JS see start position before
    // mpv has opened the file.
    pb_post(PbInput::LoadStarting(meta.id.clone()));
    pb_post(PbInput::Position(start_ms as i64 * 1000));

    if !metadata_json.is_empty() {
        jfn_theme_color_set_video_mode(meta.media_type == MT_VIDEO);
        post_metadata(&meta);
    }

    // Apply night-mode compression or loudness normalization before loadfile
    // so it takes effect on the incoming stream.
    let audio = PlaybackAudio {
        server_night: server_applied_night_mode(&url),
        gain_db: meta.normalization_gain,
    };
    if let Some(state) = INSTANCE.lock().as_mut() {
        state.playback_audio = Some(audio);
    }
    apply_playback_audio(audio);

    let Some(url_c) = js_cstr_or_warn("playerLoad url", &url) else {
        return;
    };
    let Some(ext_audio_c) = js_cstr_or_warn("playerLoad ext audio", &external_audio_url) else {
        return;
    };
    let Some(ext_sub_c) = js_cstr_or_warn("playerLoad ext sub", &external_sub_url) else {
        return;
    };
    let opts = JfnMpvLoadOptions {
        start_secs: start_ms as f64 / 1000.0,
        video_track: video_idx,
        audio_track: audio_idx,
        sub_track: sub_idx,
        external_audio_url: ext_audio_c.as_ptr(),
        external_sub_url: ext_sub_c.as_ptr(),
        is_infinite_stream,
    };
    unsafe { jfn_mpv_load_file(url_c.as_ptr(), &opts) };
}

/// Run `f` if the IPC arrived with an args list. Always returns `true` —
/// every arm using this is considered "handled" even when args are
/// missing, matching the prior behaviour.
fn with_args(args: Option<&ListValue>, f: impl FnOnce(&ListValue)) -> bool {
    if let Some(a) = args {
        f(a);
    }
    true
}

fn handle_message(message: BrowserMessage) -> bool {
    let args = message.args();

    // mpv handle not yet initialised — return false so CEF treats the message as unhandled.
    if jfn_mpv_handle_get().is_null() {
        return false;
    }

    match message.name() {
        "playerLoad" => with_args(args, handle_player_load),
        "playerStop" => {
            if let Some(state) = INSTANCE.lock().as_mut() {
                state.playback_audio = None;
            }
            jfn_mpv_stop();
            true
        }
        "playerPause" => {
            jfn_mpv_pause();
            true
        }
        "playerPlay" => {
            jfn_mpv_play();
            true
        }
        "playerSeek" => with_args(args, |a| {
            jfn_mpv_seek_absolute(list_int(a, 0) as f64 / 1000.0);
        }),
        "playerSetVolume" => with_args(args, |a| {
            jfn_mpv_set_volume(list_int(a, 0) as f64);
        }),
        "playerSetMuted" => with_args(args, |a| {
            jfn_mpv_set_muted(a.bool(0) != 0);
        }),
        "playerSetSpeed" => with_args(args, |a| {
            jfn_mpv_set_speed(list_int(a, 0) as f64 / 1000.0);
        }),
        "playerSetSubtitle" => with_args(args, |a| {
            let id = list_int(a, 0) as i64;
            jfn_logging::log(
                jfn_logging::CATEGORY_CEF,
                jfn_logging::LEVEL_INFO,
                &format!("playerSetSubtitle: {id}"),
            );
            jfn_mpv_set_subtitle_track(id);
        }),
        "playerAddSubtitle" => with_args(args, |a| {
            let url = list_string(a, 0);
            jfn_logging::log(
                jfn_logging::CATEGORY_CEF,
                jfn_logging::LEVEL_INFO,
                &format!("playerAddSubtitle: {url}"),
            );
            if let Some(c) = js_cstr_or_warn("playerAddSubtitle url", &url) {
                unsafe { jfn_mpv_sub_add(c.as_ptr()) };
            }
        }),
        "playerSetAudio" => with_args(args, |a| {
            jfn_mpv_set_audio_track(list_int(a, 0) as i64);
        }),
        "playerRefreshAudioProcessing" => {
            let audio = INSTANCE
                .lock()
                .as_ref()
                .and_then(|state| state.playback_audio);
            if let Some(audio) = audio {
                apply_playback_audio(audio);
            }
            true
        }
        "playerAddAudio" => with_args(args, |a| {
            let url = list_string(a, 0);
            jfn_logging::log(
                jfn_logging::CATEGORY_CEF,
                jfn_logging::LEVEL_INFO,
                &format!("playerAddAudio: {url}"),
            );
            if let Some(c) = js_cstr_or_warn("playerAddAudio url", &url) {
                unsafe { jfn_mpv_audio_add(c.as_ptr()) };
            }
        }),
        "playerSetAudioDelay" => with_args(args, |a| jfn_mpv_set_audio_delay(a.double(0))),
        "playerSetSubtitleDelay" => with_args(args, |a| jfn_mpv_set_subtitle_delay(a.double(0))),
        "playerSetAspectMode" => with_args(args, |a| {
            let mode = list_string(a, 0);
            if let Some(c) = js_cstr_or_warn("playerSetAspectMode", &mode) {
                unsafe { jfn_mpv_set_aspect_mode(c.as_ptr()) };
            }
        }),
        "playerOsdActive" => with_args(args, |a| {
            let active = a.bool(0) != 0;
            let mut g = INSTANCE.lock();
            let Some(st) = g.as_mut() else { return };
            if active {
                st.was_fullscreen_before_osd = jfn_playback_fullscreen();
            } else if !st.was_fullscreen_before_osd {
                jfn_platform_abi::get().set_fullscreen(false);
            }
        }),
        "toggleFullscreen" => {
            jfn_platform_abi::get().toggle_fullscreen();
            true
        }
        "saveServerUrl" => with_args(args, |a| {
            jfn_config::set_server_url(&list_string(a, 0));
            jfn_config::settings_save_async();
        }),
        "setSettingValue" => with_args(args, |a| {
            let section = list_string(a, 0);
            let key = list_string(a, 1);
            let value = list_opt_string(a, 2);
            apply_setting_value(&section, &key, value.as_deref());
        }),
        "themeColor" => with_args(args, |a| {
            let color = list_string(a, 0);
            jfn_logging::log(
                jfn_logging::CATEGORY_CEF,
                jfn_logging::LEVEL_DEBUG,
                &format!("themeColor IPC: {color}"),
            );
            if let Some(c) = js_cstr_or_warn("themeColor", &color) {
                let rgb = unsafe { jfn_cef_parse_color(c.as_ptr()) };
                jfn_theme_color_on_color(rgb);
            }
        }),
        "notifyMetadata" => with_args(args, |a| {
            let meta = parse_metadata_json(&list_string(a, 0));
            jfn_theme_color_set_video_mode(meta.media_type == MT_VIDEO);
            post_metadata(&meta);
        }),
        "notifyArtwork" => with_args(args, |a| {
            pb_post(PbInput::Artwork(list_string(a, 0)));
        }),
        "notifyQueueChange" => with_args(args, |a| {
            pb_post(PbInput::QueueCaps {
                can_go_next: a.bool(0) != 0,
                can_go_prev: a.bool(1) != 0,
            });
        }),
        "notifyPlaybackState" => {
            // mpv is the authoritative source via coordinator; ignore JS hint.
            true
        }
        "notifySeek" => with_args(args, |a| {
            pb_post(PbInput::Seeked(list_int(a, 0) as i64 * 1000));
        }),
        "appExit" => {
            jfn_shutdown_initiate();
            true
        }
        "openConfigDir" => {
            jfn_logging::log(
                jfn_logging::CATEGORY_CEF,
                jfn_logging::LEVEL_INFO,
                "Opening mpv home directory",
            );
            if let Some(p) = crate::platform_ops::ops() {
                p.open_path(&jfn_paths::mpv_home());
            }
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        LEGACY_NIGHT_PRESET, LOCAL_NIGHT_AF, MT_VIDEO, audio_filter_for_playback,
        parse_metadata_json, parse_normalization_gain_db, server_applied_night_mode,
    };
    use serde_json::{Map, Value};

    fn obj(json: &str) -> Map<String, Value> {
        let parsed: Value = serde_json::from_str(json).expect("json");
        match parsed {
            Value::Object(m) => m,
            _ => Map::new(),
        }
    }

    #[test]
    fn prefers_normalization_gain_over_lufs() {
        let d = obj(r#"{"NormalizationGain":4.5,"LUFS":-23.0}"#);
        assert_eq!(parse_normalization_gain_db(&d), Some(4.5));
    }

    #[test]
    fn converts_raw_lufs_to_replaygain2_gain() {
        let d = obj(r#"{"LUFS":-23.7}"#);
        let gain = parse_normalization_gain_db(&d).expect("gain");
        assert!((gain - 5.7).abs() < 1e-6);
    }

    #[test]
    fn integer_lufs_converts() {
        let d = obj(r#"{"LUFS":-14}"#);
        assert_eq!(parse_normalization_gain_db(&d), Some(-4.0));
    }

    #[test]
    fn missing_loudness_fields_are_none() {
        let d = obj(r#"{"Name":"Movie"}"#);
        assert_eq!(parse_normalization_gain_db(&d), None);
    }

    #[test]
    fn player_load_metadata_reads_normalization_gain() {
        let meta =
            parse_metadata_json(r#"{"Name":"Ep","Type":"Episode","NormalizationGain":3.25}"#);
        assert_eq!(meta.normalization_gain, Some(3.25));
        assert_eq!(meta.media_type, MT_VIDEO);
    }

    #[test]
    fn detects_night_mode_query_param() {
        assert!(server_applied_night_mode(
            "http://host/Videos/x/master.m3u8?api_key=a&AudioCompression=Night"
        ));
        assert!(server_applied_night_mode(
            "http://host/v?audiocompression=night&static=true"
        ));
        assert!(!server_applied_night_mode(
            "http://host/v?AudioCompression=None"
        ));
        assert!(!server_applied_night_mode("http://host/v"));
        assert!(!server_applied_night_mode(
            "http://host/AudioCompression=Night"
        ));
    }

    #[test]
    fn local_night_replaces_normalization_filter() {
        assert_eq!(
            audio_filter_for_playback(true, false, "lavfi=[loudnorm]", Some(1.0)),
            LOCAL_NIGHT_AF
        );
    }

    #[test]
    fn server_night_keeps_static_gain() {
        assert_eq!(
            audio_filter_for_playback(true, true, "lavfi=[loudnorm]", Some(1.5)),
            "volume=1.500dB"
        );
    }

    #[test]
    fn normalization_off_clears_the_filter() {
        assert_eq!(audio_filter_for_playback(false, false, "", None), "");
        assert_eq!(
            audio_filter_for_playback(false, false, "lavfi=[loudnorm]", None),
            "lavfi=[loudnorm]"
        );
    }

    #[test]
    fn night_preset_retains_compression_with_measured_gain() {
        assert_eq!(
            audio_filter_for_playback(false, false, LEGACY_NIGHT_PRESET, Some(1.5)),
            LEGACY_NIGHT_PRESET
        );
    }
}
