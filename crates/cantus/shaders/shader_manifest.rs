use ::isthmus::{Blend, __private::ShaderEntry};
pub(super) const SHADERS: &[ShaderEntry] = &[
    unsafe {
        ShaderEntry::new(
            "glass text",
            Blend::Over,
            0usize,
            None,
            false,
            [
                concat!("isthmus_glass_text_vertex", "\0"),
                concat!("isthmus_glass_text_fragment", "\0"),
            ],
            [
                include_bytes!(concat!(env!("OUT_DIR"), "/", "glass_text_vertex.spv")),
                include_bytes!(concat!(env!("OUT_DIR"), "/", "glass_text_fragment.spv")),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "launcher entries",
            Blend::Over,
            0usize,
            None,
            false,
            [
                concat!("isthmus_launcher_entries_vertex", "\0"),
                concat!("isthmus_launcher_entries_fragment", "\0"),
            ],
            [
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "launcher_entries_vertex.spv")
                ),
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "launcher_entries_fragment.spv")
                ),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "launcher icon",
            Blend::Over,
            1usize,
            None,
            false,
            [
                concat!("isthmus_launcher_icon_vertex", "\0"),
                concat!("isthmus_launcher_icon_fragment", "\0"),
            ],
            [
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "launcher_icon_vertex.spv")
                ),
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "launcher_icon_fragment.spv")
                ),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "launcher search",
            Blend::Over,
            0usize,
            None,
            false,
            [
                concat!("isthmus_launcher_search_vertex", "\0"),
                concat!("isthmus_launcher_search_fragment", "\0"),
            ],
            [
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "launcher_search_vertex.spv")
                ),
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "launcher_search_fragment.spv")
                ),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "lyric badge",
            Blend::Over,
            0usize,
            None,
            false,
            [
                concat!("isthmus_lyric_badge_vertex", "\0"),
                concat!("isthmus_lyric_badge_fragment", "\0"),
            ],
            [
                include_bytes!(concat!(env!("OUT_DIR"), "/", "lyric_badge_vertex.spv")),
                include_bytes!(concat!(env!("OUT_DIR"), "/", "lyric_badge_fragment.spv")),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "lyric line",
            Blend::Over,
            0usize,
            None,
            false,
            [
                concat!("isthmus_lyric_line_vertex", "\0"),
                concat!("isthmus_lyric_line_fragment", "\0"),
            ],
            [
                include_bytes!(concat!(env!("OUT_DIR"), "/", "lyric_line_vertex.spv")),
                include_bytes!(concat!(env!("OUT_DIR"), "/", "lyric_line_fragment.spv")),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "playhead",
            Blend::Over,
            0usize,
            None,
            false,
            [
                concat!("isthmus_playhead_vertex", "\0"),
                concat!("isthmus_playhead_fragment", "\0"),
            ],
            [
                include_bytes!(concat!(env!("OUT_DIR"), "/", "playhead_vertex.spv")),
                include_bytes!(concat!(env!("OUT_DIR"), "/", "playhead_fragment.spv")),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "playlist tile",
            Blend::Over,
            1usize,
            None,
            false,
            [
                concat!("isthmus_playlist_tile_vertex", "\0"),
                concat!("isthmus_playlist_tile_fragment", "\0"),
            ],
            [
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "playlist_tile_vertex.spv")
                ),
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "playlist_tile_fragment.spv")
                ),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "spark",
            Blend::Add,
            0usize,
            None,
            false,
            [
                concat!("isthmus_spark_vertex", "\0"),
                concat!("isthmus_spark_fragment", "\0"),
            ],
            [
                include_bytes!(concat!(env!("OUT_DIR"), "/", "spark_vertex.spv")),
                include_bytes!(concat!(env!("OUT_DIR"), "/", "spark_fragment.spv")),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "status OSD icon",
            Blend::Over,
            0usize,
            None,
            false,
            [
                concat!("isthmus_status_osd_icon_vertex", "\0"),
                concat!("isthmus_status_osd_icon_fragment", "\0"),
            ],
            [
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "status_osd_icon_vertex.spv")
                ),
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "status_osd_icon_fragment.spv")
                ),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "status OSD text",
            Blend::Over,
            0usize,
            None,
            false,
            [
                concat!("isthmus_status_osd_text_vertex", "\0"),
                concat!("isthmus_status_osd_text_fragment", "\0"),
            ],
            [
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "status_osd_text_vertex.spv")
                ),
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "status_osd_text_fragment.spv")
                ),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "status audio",
            Blend::Over,
            0usize,
            None,
            false,
            [
                concat!("isthmus_status_audio_vertex", "\0"),
                concat!("isthmus_status_audio_fragment", "\0"),
            ],
            [
                include_bytes!(concat!(env!("OUT_DIR"), "/", "status_audio_vertex.spv")),
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "status_audio_fragment.spv")
                ),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "status battery",
            Blend::Over,
            0usize,
            None,
            false,
            [
                concat!("isthmus_status_battery_vertex", "\0"),
                concat!("isthmus_status_battery_fragment", "\0"),
            ],
            [
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "status_battery_vertex.spv")
                ),
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "status_battery_fragment.spv")
                ),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "status graph",
            Blend::Over,
            0usize,
            None,
            false,
            [
                concat!("isthmus_status_graph_vertex", "\0"),
                concat!("isthmus_status_graph_fragment", "\0"),
            ],
            [
                include_bytes!(concat!(env!("OUT_DIR"), "/", "status_graph_vertex.spv")),
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "status_graph_fragment.spv")
                ),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "status power",
            Blend::Over,
            0usize,
            None,
            false,
            [
                concat!("isthmus_status_power_vertex", "\0"),
                concat!("isthmus_status_power_fragment", "\0"),
            ],
            [
                include_bytes!(concat!(env!("OUT_DIR"), "/", "status_power_vertex.spv")),
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "status_power_fragment.spv")
                ),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "status sky",
            Blend::Over,
            0usize,
            None,
            false,
            [
                concat!("isthmus_status_sky_vertex", "\0"),
                concat!("isthmus_status_sky_fragment", "\0"),
            ],
            [
                include_bytes!(concat!(env!("OUT_DIR"), "/", "status_sky_vertex.spv")),
                include_bytes!(concat!(env!("OUT_DIR"), "/", "status_sky_fragment.spv")),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "track body",
            Blend::Over,
            1usize,
            None,
            false,
            [
                concat!("isthmus_track_body_vertex", "\0"),
                concat!("isthmus_track_body_fragment", "\0"),
            ],
            [
                include_bytes!(concat!(env!("OUT_DIR"), "/", "track_body_vertex.spv")),
                include_bytes!(concat!(env!("OUT_DIR"), "/", "track_body_fragment.spv")),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "track icon",
            Blend::Over,
            1usize,
            None,
            false,
            [
                concat!("isthmus_track_icon_vertex", "\0"),
                concat!("isthmus_track_icon_fragment", "\0"),
            ],
            [
                include_bytes!(concat!(env!("OUT_DIR"), "/", "track_icon_vertex.spv")),
                include_bytes!(concat!(env!("OUT_DIR"), "/", "track_icon_fragment.spv")),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "track text",
            Blend::Over,
            0usize,
            None,
            false,
            [
                concat!("isthmus_track_text_vertex", "\0"),
                concat!("isthmus_track_text_fragment", "\0"),
            ],
            [
                include_bytes!(concat!(env!("OUT_DIR"), "/", "track_text_vertex.spv")),
                include_bytes!(concat!(env!("OUT_DIR"), "/", "track_text_fragment.spv")),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "weather forecast",
            Blend::Over,
            0usize,
            None,
            false,
            [
                concat!("isthmus_weather_forecast_vertex", "\0"),
                concat!("isthmus_weather_forecast_fragment", "\0"),
            ],
            [
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "weather_forecast_vertex.spv")
                ),
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "weather_forecast_fragment.spv")
                ),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "weather pill",
            Blend::Over,
            0usize,
            None,
            false,
            [
                concat!("isthmus_weather_pill_vertex", "\0"),
                concat!("isthmus_weather_pill_fragment", "\0"),
            ],
            [
                include_bytes!(concat!(env!("OUT_DIR"), "/", "weather_pill_vertex.spv")),
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "weather_pill_fragment.spv")
                ),
            ],
        )
    },
    unsafe {
        ShaderEntry::new(
            "weather text",
            Blend::Over,
            0usize,
            None,
            false,
            [
                concat!("isthmus_weather_text_vertex", "\0"),
                concat!("isthmus_weather_text_fragment", "\0"),
            ],
            [
                include_bytes!(concat!(env!("OUT_DIR"), "/", "weather_text_vertex.spv")),
                include_bytes!(
                    concat!(env!("OUT_DIR"), "/", "weather_text_fragment.spv")
                ),
            ],
        )
    },
];
