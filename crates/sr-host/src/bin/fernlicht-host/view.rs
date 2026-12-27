//! What the window says and where it says it. No Windows calls in here.

use sr_host::status::{Phase, Status};

/// What the window itself found out about this PC.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Machine {
    /// Address in the local network; empty without a network.
    pub address: String,
    /// Whether there is an ffmpeg.
    pub ffmpeg: bool,
    /// Whether the driver for virtual controllers is installed.
    pub controllers: bool,
    /// Whether the host starts with Windows.
    pub autostart: bool,
    /// Whether an installation is running.
    pub installing: bool,
}

/// The colour of the status line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Busy,
    Good,
    Bad,
}

/// Everything there is to click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Copy,
    Ffmpeg,
    Controllers,
    Autostart,
    Log,
    Quit,
}

impl Button {
    pub const ALL: [Button; 6] = [
        Button::Copy,
        Button::Ffmpeg,
        Button::Controllers,
        Button::Autostart,
        Button::Log,
        Button::Quit,
    ];

    /// The control id. Windows uses the small ones for Enter and Escape.
    pub fn id(self) -> usize {
        100 + self as usize
    }

    pub fn from_id(id: usize) -> Option<Self> {
        Self::ALL.into_iter().find(|b| b.id() == id)
    }
}

/// The window's content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub tone: Tone,
    pub headline: String,
    pub detail: String,
    pub address: String,
    pub key: String,
    pub copied: bool,
    pub autostart: bool,
    pub ask_ffmpeg: bool,
    pub ask_controllers: bool,
    /// Whether somebody is connected.
    pub live: bool,
}

/// An encoder's name as people know it.
fn encoder_name(encoder: &str) -> &str {
    match encoder {
        "h264_nvenc" => "NVIDIA NVENC",
        "h264_amf" => "AMD AMF",
        "h264_qsv" => "Intel Quick Sync",
        "h264_mf" => "Media Foundation",
        "libx264" => "x264",
        other => other,
    }
}

impl View {
    pub fn new(status: &Status, machine: &Machine, copied: bool) -> Self {
        let encoder = status.encoder.map(|(name, on_gpu)| {
            let place = if on_gpu { "Grafikkarte" } else { "Prozessor" };
            format!("{place} ({})", encoder_name(name))
        });
        let ask_ffmpeg = !machine.ffmpeg && !machine.installing;
        let (tone, headline, detail) = match &status.phase {
            Phase::Failed(why) => (Tone::Bad, "Host läuft nicht".into(), why.clone()),
            Phase::Streaming => {
                let mut detail = match status.video {
                    Some((w, h, fps, kbps)) => format!(
                        "{w}×{h}, {fps} Bilder/s, bis {} Mbit/s",
                        (kbps + 500) / 1000
                    ),
                    None => "Bild startet …".into(),
                };
                if let Some((level, automatic)) = status.level {
                    let how = if automatic { " (automatisch)" } else { "" };
                    detail += &format!("\nDatenverbrauch: {}{how}", level.title());
                }
                if let Some(encoder) = encoder {
                    detail += &format!("\nVideo über {encoder}");
                }
                let headline = format!("Verbunden mit {}", status.client);
                (Tone::Good, headline, detail)
            }
            _ if machine.installing => (
                Tone::Busy,
                "Installation läuft …".into(),
                "Das schwarze Fenster zeigt, wie weit sie ist, und fragt vielleicht etwas.".into(),
            ),
            Phase::Preparing => (
                Tone::Busy,
                "Wird vorbereitet …".into(),
                "Sucht den besten Video-Encoder dieses PCs.".into(),
            ),
            Phase::Waiting if !machine.ffmpeg => (
                Tone::Bad,
                "ffmpeg fehlt".into(),
                "Ohne ffmpeg kommt kein Bild an. Einmal installieren genügt.".into(),
            ),
            Phase::Waiting if !status.problem.is_empty() => (
                Tone::Bad,
                "Kein Video-Encoder läuft".into(),
                "Grafiktreiber und ffmpeg aktualisieren, dann den Host neu starten. \
                 Den Grund nennt das Protokoll."
                    .into(),
            ),
            Phase::Waiting if machine.address.is_empty() => (
                Tone::Bad,
                "Kein Netzwerk".into(),
                "Diesen PC mit dem WLAN oder einem Netzwerkkabel verbinden.".into(),
            ),
            Phase::Waiting => {
                let mut detail = "Fernlicht auf Handy, Tablet oder Mac öffnen.".to_string();
                if let Some(encoder) = encoder {
                    detail += &format!("\nVideo über {encoder}");
                }
                (Tone::Good, "Bereit".into(), detail)
            }
        };
        View {
            tone,
            headline,
            detail,
            address: or_dash(&machine.address),
            key: or_dash(&status.key),
            copied,
            autostart: machine.autostart,
            ask_ffmpeg,
            ask_controllers: !machine.controllers && !machine.installing,
            live: status.phase == Phase::Streaming,
        }
    }

    /// What a button says.
    pub fn label(&self, button: Button) -> &'static str {
        match button {
            Button::Copy if self.copied => "Kopiert",
            Button::Copy => "Kopieren",
            Button::Ffmpeg => "ffmpeg installieren",
            Button::Controllers => "Controller-Treiber installieren",
            Button::Autostart => "Mit Windows starten",
            Button::Log => "Protokoll",
            Button::Quit => "Beenden",
        }
    }

    /// The text beside the clock.
    pub fn tip(&self) -> String {
        format!("Fernlicht Host: {}", self.headline)
    }
}

fn or_dash(text: &str) -> String {
    if text.is_empty() { "–" } else { text }.to_string()
}

/// A rectangle in pixels at 100 % scaling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

const fn area(x: i32, y: i32, w: i32, h: i32) -> Area {
    Area { x, y, w, h }
}

pub const WIDTH: i32 = 460;
const EDGE: i32 = 24;
const INNER: i32 = WIDTH - 2 * EDGE;

pub const DOT: Area = area(EDGE, 22, 22, 30);
pub const HEADLINE: Area = area(EDGE + 24, 22, INNER - 24, 30);
pub const DETAIL: Area = area(EDGE, 58, INNER, 60);
pub const CARD: Area = area(EDGE, 128, INNER, 124);
pub const ADDRESS_LABEL: Area = area(EDGE + 16, 138, 200, 18);
pub const ADDRESS: Area = area(EDGE + 16, 156, INNER - 32, 28);
pub const KEY_LABEL: Area = area(EDGE + 16, 194, 200, 18);
pub const KEY: Area = area(EDGE + 16, 212, INNER - 32 - 108, 28);
const COPY: Area = area(EDGE + INNER - 16 - 100, 208, 100, 32);
const BELOW_CARD: i32 = CARD.y + CARD.h + 16;

/// Where the visible buttons go, and the height the window needs for them.
pub fn layout(view: &View) -> (i32, Vec<(Button, Area)>) {
    let mut buttons = vec![(Button::Copy, COPY)];
    let mut y = BELOW_CARD;
    for (button, wanted) in [
        (Button::Ffmpeg, view.ask_ffmpeg),
        (Button::Controllers, view.ask_controllers),
    ] {
        if wanted {
            buttons.push((button, area(EDGE, y, INNER, 40)));
            y += 48;
        }
    }
    buttons.push((Button::Autostart, area(EDGE, y, 190, 32)));
    buttons.push((Button::Log, area(EDGE + INNER - 204, y, 98, 32)));
    buttons.push((Button::Quit, area(EDGE + INNER - 98, y, 98, 32)));
    (y + 32 + 20, buttons)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sr_core::Level;

    fn ready() -> (Status, Machine) {
        let status = Status {
            phase: Phase::Waiting,
            key: "geheim-geheim".into(),
            encoder: Some(("h264_nvenc", true)),
            ..Status::default()
        };
        let machine = Machine {
            address: "192.168.1.5".into(),
            ffmpeg: true,
            controllers: true,
            ..Machine::default()
        };
        (status, machine)
    }

    fn overlap(a: Area, b: Area) -> bool {
        a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
    }

    #[test]
    fn a_ready_host_shows_what_a_client_needs() {
        let (status, machine) = ready();
        let view = View::new(&status, &machine, false);
        assert_eq!((view.tone, view.headline.as_str()), (Tone::Good, "Bereit"));
        assert!(view.detail.contains("Grafikkarte (NVIDIA NVENC)"));
        assert_eq!(view.address, "192.168.1.5");
        assert_eq!(view.key, "geheim-geheim");
        assert!(!view.ask_ffmpeg && !view.ask_controllers && !view.live);
    }

    #[test]
    fn what_is_missing_comes_before_ready() {
        let (mut status, mut machine) = ready();
        machine.address.clear();
        assert_eq!(
            View::new(&status, &machine, false).headline,
            "Kein Netzwerk"
        );
        status.problem = "h264_nvenc: no capable devices".into();
        let view = View::new(&status, &machine, false);
        assert_eq!(view.headline, "Kein Video-Encoder läuft");
        machine.ffmpeg = false;
        let view = View::new(&status, &machine, false);
        assert_eq!(view.headline, "ffmpeg fehlt");
        assert!(view.ask_ffmpeg);
        machine.installing = true;
        let view = View::new(&status, &machine, false);
        assert_eq!(view.tone, Tone::Busy);
        assert!(!view.ask_ffmpeg);
    }

    #[test]
    fn a_running_stream_is_described() {
        let (mut status, machine) = ready();
        status.phase = Phase::Streaming;
        status.client = "192.168.1.9".into();
        status.video = Some((1920, 1080, 60, 14_600));
        status.encoder = Some(("libx264", false));
        let view = View::new(&status, &machine, false);
        assert_eq!(view.headline, "Verbunden mit 192.168.1.9");
        assert_eq!(
            view.detail,
            "1920×1080, 60 Bilder/s, bis 15 Mbit/s\nVideo über Prozessor (x264)"
        );
        assert!(view.live);
        status.level = Some((Level::Ultra, true));
        let view = View::new(&status, &machine, false);
        assert!(view
            .detail
            .contains("\nDatenverbrauch: Ultrasparsam (automatisch)\n"));
    }

    #[test]
    fn nothing_overlaps_or_sticks_out() {
        let (status, mut machine) = ready();
        for missing in 0..4 {
            machine.ffmpeg = missing & 1 == 0;
            machine.controllers = missing & 2 == 0;
            let (height, buttons) = layout(&View::new(&status, &machine, false));
            let texts = [HEADLINE, DETAIL, ADDRESS_LABEL, ADDRESS, KEY_LABEL, KEY];
            let all: Vec<_> = buttons.iter().map(|b| b.1).chain(texts).collect();
            for (i, a) in all.iter().enumerate() {
                assert!(a.x >= EDGE && a.x + a.w <= WIDTH - EDGE && a.y + a.h < height);
                assert!(all[i + 1..].iter().all(|b| !overlap(*a, *b)), "{a:?}");
            }
        }
    }

    #[test]
    fn buttons_are_found_by_their_id() {
        for button in Button::ALL {
            assert_eq!(Button::from_id(button.id()), Some(button));
        }
        assert_eq!(Button::from_id(1), None);
    }
}
