//! 统计信息: the numbers and the last minute's charts that a plate shows
//! over a watched share, and over the preview of this user's own share.

use howl_client::{
    Member, Reach, Room, STATS_HISTORY, Sample, SendStats, Via, WatchLayers, WatchStats,
};
use nsh_core::canvas::{LineCap, LineJoin};
use nsh_core::prelude::{Painter, Rgba};

use crate::language::Word;
use crate::share::{layer_label, layer_shown};
use crate::{scene, strings};

/// What the plate shows: a line per number, then a chart of the frame
/// rate and one of the bitrate.
#[derive(Clone, Debug, PartialEq)]
pub struct Overlay {
    pub lines: Vec<Line>,
    pub charts: [Chart; 2],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub name: String,
    pub value: String,
}

/// A sparkline under its name and the newest value.
#[derive(Clone, Debug, PartialEq)]
pub struct Chart {
    pub name: Word,
    pub now: String,
    /// Oldest first, each from 0 to 1 of the largest in the minute.
    pub points: Vec<f32>,
}

fn line(name: impl Into<String>, value: impl Into<String>) -> Line {
    Line {
        name: name.into(),
        value: value.into(),
    }
}

/// The two charts of `history`, whose newest second says `now`; before
/// the first second comes, its numbers are not known.
fn charts(now: Option<Sample>, history: &[Sample]) -> [Chart; 2] {
    let chart = |name, now: Option<String>, of: fn(&Sample) -> u32| Chart {
        name,
        now: now.unwrap_or_else(|| strings::NOT_KNOWN.to_owned()),
        points: points(history.iter().map(of)),
    };
    [
        chart(strings::FRAME_RATE, now.map(|n| strings::fps(n.fps)), |s| {
            s.fps
        }),
        chart(strings::BITRATE, now.map(|n| rate(n.bitrate)), |s| {
            s.bitrate
        }),
    ]
}

fn points(values: impl Iterator<Item = u32> + Clone) -> Vec<f32> {
    let most = values.clone().max().unwrap_or(0).max(1) as f32;
    values.map(|v| v as f32 / most).collect()
}

fn path(via: Via) -> &'static str {
    match via {
        Via::Direct(Reach::V6) => strings::VIA_V6.get(),
        Via::Direct(Reach::Lan) => strings::VIA_LAN.get(),
        Via::Direct(Reach::V4) => strings::VIA_V4.get(),
        Via::Relay => strings::VIA_RELAY.get(),
    }
}

fn rate(bps: u32) -> String {
    strings::mbps(f64::from(bps) / 1e6)
}

/// The plate over the share this user watches, `layers` as its menu
/// shows them; before the first second comes, its numbers are not known.
pub fn watched(stats: Option<&WatchStats>, layers: &WatchLayers) -> Overlay {
    let known = |v: Option<String>| v.unwrap_or_else(|| strings::NOT_KNOWN.to_owned());
    let size = stats.and_then(|s| s.size);
    let path = stats.and_then(|s| s.via).map(path);
    Overlay {
        lines: vec![
            line(
                strings::RESOLUTION.get(),
                known(size.map(|l| strings::resolution(l.width, l.height))),
            ),
            line(
                strings::LOSS.get(),
                known(stats.map(|s| strings::permille(s.loss_permille))),
            ),
            line(
                strings::ROUND_TRIP.get(),
                known(stats.and_then(|s| s.rtt_ms).map(strings::round_trip)),
            ),
            line(strings::PATH.get(), known(path.map(str::to_owned))),
            line(strings::WATCH_QUALITY.get(), layer_shown(layers)),
        ],
        charts: match stats {
            Some(s) => charts(
                Some(Sample {
                    fps: s.fps,
                    bitrate: s.bitrate,
                }),
                &s.history,
            ),
            None => charts(None, &[]),
        },
    }
}

/// The plate over the preview: what all layers send, each layer, how
/// many watch, and each watcher `room` names, in its order: the layer
/// they get, what their path carries, the round trip and the path.
pub fn sent(stats: Option<&SendStats>, room: Option<&Room>) -> Overlay {
    let Some(s) = stats else {
        return Overlay {
            lines: vec![line(strings::WATCHER_COUNT.get(), strings::NOT_KNOWN)],
            charts: charts(None, &[]),
        };
    };
    let layers = s.layers.iter().map(|l| {
        let value = if l.running {
            strings::layer_rate(&strings::fps(l.fps), &rate(l.bitrate))
        } else {
            strings::LAYER_PAUSED.get().to_owned()
        };
        line(layer_label(l.size), value)
    });
    let mut watching: Vec<Member> = (room.iter().flat_map(|r| &r.members))
        .filter(|m| s.watchers.iter().any(|w| w.user == m.id))
        .cloned()
        .collect();
    scene::in_order(&mut watching);
    let watchers = watching.into_iter().filter_map(|m| {
        let w = s.watchers.iter().find(|w| w.user == m.id)?;
        let layer = w.layer.and_then(|i| s.layers.get(usize::from(i)));
        let layer = layer.map_or_else(|| strings::NOT_KNOWN.to_owned(), |l| layer_label(l.size));
        let rtt = w.rtt_ms.map(strings::round_trip).unwrap_or_default();
        let path = w.via.map_or(strings::NOT_KNOWN, path);
        let value = strings::dotted(&[&layer, &rate(w.estimate), &rtt, path]);
        Some(line(
            scene::full_name(&m.name, m.suffix.as_deref(), false),
            value,
        ))
    });
    Overlay {
        lines: layers
            .chain([line(
                strings::WATCHER_COUNT.get(),
                s.watchers.len().to_string(),
            )])
            .chain(watchers)
            .collect(),
        charts: charts(
            Some(Sample {
                fps: s.fps,
                bitrate: s.bitrate,
            }),
            &s.history,
        ),
    }
}

/// The chart of `points` in `color`, `width` by `height`: a minute
/// across, the newest second at the right edge, so a minute not yet full
/// grows from the right.
pub fn sparkline(points: &[f32], width: f32, height: f32, color: Rgba) -> Painter {
    const STROKE: f32 = 1.5;
    let step = width / (STATS_HISTORY - 1) as f32;
    let skip = STATS_HISTORY.saturating_sub(points.len());
    let y = |p: f32| STROKE / 2.0 + (1.0 - p.clamp(0.0, 1.0)) * (height - STROKE);
    let mut painter = Painter::new()
        .stroke_color(color)
        .line_width(STROKE)
        .line_cap(LineCap::Round)
        .line_join(LineJoin::Round)
        .begin_path();
    let tail = &points[points.len().saturating_sub(STATS_HISTORY)..];
    for (i, p) in tail.iter().enumerate() {
        let x = (skip + i) as f32 * step;
        painter = match i {
            0 => painter.move_to(x, y(*p)),
            _ => painter.line_to(x, y(*p)),
        };
    }
    match tail.len() {
        0 | 1 => painter,
        _ => painter.stroke(),
    }
}

#[cfg(test)]
mod tests {
    use howl_client::{LayerStats, ShareLayer, UserId, WatcherStats};

    use super::*;
    use crate::fixture::{self, member};

    fn layer(width: u32, height: u32) -> ShareLayer {
        ShareLayer { width, height }
    }

    fn values(o: &Overlay) -> Vec<(&str, &str)> {
        (o.lines.iter())
            .map(|l| (l.name.as_str(), l.value.as_str()))
            .collect()
    }

    /// The watcher's plate names the picture, the loss, the round trip,
    /// the path, and the layer; its charts follow the minute, scaled to
    /// its largest second.
    #[test]
    fn a_watched_share_shows_its_numbers_and_its_minute() {
        let layers = WatchLayers {
            offered: vec![layer(1920, 1080), layer(1280, 720)],
            getting: Some(1),
            chosen: None,
        };
        let stats = WatchStats {
            sharer: UserId([1; 32]),
            layer: Some(1),
            size: Some(layer(1280, 720)),
            fps: 30,
            bitrate: 2_500_000,
            loss_permille: 12,
            rtt_ms: Some(24),
            via: Some(Via::Relay),
            offered: Some(Reach::V4),
            history: vec![
                Sample {
                    fps: 60,
                    bitrate: 5_000_000,
                },
                Sample {
                    fps: 30,
                    bitrate: 2_500_000,
                },
            ],
        };
        let o = watched(Some(&stats), &layers);
        assert_eq!(
            values(&o),
            [
                ("分辨率", "1280×720"),
                ("丢包率", "1.2%"),
                ("往返延迟", "24 ms"),
                ("连接", "服务器转发"),
                ("观看画质", "自动（720p）"),
            ]
        );
        let [fps, bitrate] = &o.charts;
        assert_eq!((fps.name.get(), fps.now.as_str()), ("帧率", "30 fps"));
        assert_eq!(
            (bitrate.name.get(), bitrate.now.as_str()),
            ("码率", "2.5 Mbps")
        );
        assert_eq!(fps.points, [1.0, 0.5]);
        assert_eq!(bitrate.points, [1.0, 0.5]);

        let o = watched(None, &layers);
        assert_eq!(o.lines[0].value, "—", "before the first second");
        assert_eq!(o.lines[4].value, "自动（720p）");
        assert!(o.charts[0].points.is_empty());
        let nows = o.charts.map(|c| c.now);
        assert_eq!(nows, ["—", "—"], "no second came, so no rate is known");
    }

    /// Each path names itself in the owner's words, best first; a lane
    /// with no path yet shows none.
    #[test]
    fn each_path_shows_its_own_words() {
        let shown = [
            Via::Direct(Reach::V6),
            Via::Direct(Reach::Lan),
            Via::Direct(Reach::V4),
            Via::Relay,
        ]
        .map(path);
        assert_eq!(shown, ["IPv6 直连", "局域网", "IPv4 打洞", "服务器转发"]);
        let stats = WatchStats {
            sharer: UserId([1; 32]),
            layer: None,
            size: None,
            fps: 0,
            bitrate: 0,
            loss_permille: 0,
            rtt_ms: None,
            via: None,
            offered: None,
            history: Vec::new(),
        };
        let layers = WatchLayers {
            offered: Vec::new(),
            getting: None,
            chosen: None,
        };
        let o = watched(Some(&stats), &layers);
        assert_eq!(o.lines[3].value, "—", "no path yet");
    }

    /// The sharer's plate names each layer, paused or at its rate,
    /// counts the watchers, and names each in the room's order: the
    /// layer they get, what their path carries, the round trip and the
    /// path.
    #[test]
    fn a_sent_share_shows_each_layer_and_its_watchers() {
        let watcher = |n| WatcherStats {
            user: UserId([n; 32]),
            layer: Some(0),
            estimate: 9_000_000,
            rtt_ms: None,
            via: Some(Via::Direct(Reach::Lan)),
            offered: Some(Reach::Lan),
        };
        let room = fixture::room(vec![member(1, 1), member(2, 1), member(3, 1)]);
        let stats = SendStats {
            fps: 60,
            bitrate: 6_000_000,
            layers: vec![
                LayerStats {
                    size: layer(1920, 1080),
                    running: true,
                    fps: 60,
                    bitrate: 6_000_000,
                },
                LayerStats {
                    size: layer(1280, 720),
                    running: false,
                    fps: 0,
                    bitrate: 0,
                },
            ],
            watchers: vec![
                WatcherStats {
                    layer: None,
                    rtt_ms: Some(24),
                    via: Some(Via::Relay),
                    ..watcher(3)
                },
                watcher(2),
            ],
            history: vec![Sample::default(); 70],
        };
        let o = sent(Some(&stats), Some(&room));
        assert_eq!(
            values(&o),
            [
                ("1080p", "60 fps · 6 Mbps"),
                ("720p", "已暂停"),
                ("观看人数", "2"),
                ("m2", "1080p · 9 Mbps · 局域网"),
                ("m3", "— · 9 Mbps · 24 ms · 服务器转发"),
            ]
        );
        assert_eq!(o.charts[1].now, "6 Mbps");
        assert_eq!(o.charts[0].points, vec![0.0; 70], "all zero stays flat");
        assert_eq!(values(&sent(None, Some(&room))), [("观看人数", "—")]);
    }
}
