//! What the program does: the list of hosts, a session in a window, or one
//! without a window that prints counters.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use crate::media::MacMedia;
use crate::{args, connect, gui, journal, media};
use sr_viewer::connect::{explain, may_return, reconnect};
use sr_viewer::hosts::Host;
use sr_viewer::{Knock, Quality, Session};

const USAGE: &str = "usage: srclient --connect <ip:port> [--also ip:port] [--key secret]
                [--codec h264|hevc|av1]
                [--fps n] [--bitrate kbps] [--height px] [--level name]
                [--take] [--fullscreen] [--seconds n] [--headless]
  --also       another address of the same host, for when the first one fails
  --key        the host's key (or env SR_KEY; else the one saved in the app)
  --codec      the best one the host may use (default: what this Mac can do)
  --fps, --bitrate, --height
               the picture to ask the host for (default: it chooses)
  --level      how much data to take: quality, balanced, saving, ultra or extreme
               (default: as much as the network carries, tested all the time, and
               little on the hotspot of a phone)
  --take       even if another client is connected: its session ends
  --headless   no window: receive for --seconds (default 10) and print counters
  Without --connect a list of hosts opens.
  In the window, Ctrl+Option+Cmd+Q ends the session and Ctrl+Option+Cmd+M toggles the
  game mouse mode; all other keys go to the host.";

pub fn run() {
    // Finder may pass a process serial number.
    let args = std::env::args()
        .filter(|a| !a.starts_with("-psn_"))
        .collect::<Vec<_>>();
    let args = match args::Args::parse(&args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("srclient: {e}\n{USAGE}");
            std::process::exit(2);
        }
    };
    journal::begin(!args.headless);
    // The answer comes later, but in time for the first session.
    gui::cost();
    let codec = match args.codec.as_str() {
        "" => media::best_codec(),
        name => sr_core::Codec::parse(name).unwrap_or_else(|| {
            eprintln!("srclient: unknown codec: {name}");
            std::process::exit(2);
        }),
    };
    let key = args
        .key
        .clone()
        .or_else(|| std::env::var("SR_KEY").ok())
        .filter(|k| !k.is_empty());

    let Some(addr) = args.connect else {
        if args.headless {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
        host_list(codec, args.fullscreen);
        return;
    };
    let key = key.or_else(|| connect::saved_key(addr).filter(|k| !k.is_empty()));
    let knock = Knock {
        take: args.take,
        ..Knock::default()
    };
    let session = match Session::connect_any(addr, &args.also, codec, key.as_deref(), knock) {
        Ok(s) => s,
        Err(e) => fail(&e),
    };
    let asked = Quality {
        // Only the height counts; the picture keeps its shape.
        width: if args.height > 0 { 7680 } else { 0 },
        height: args.height,
        fps: args.fps,
        bitrate_kbps: args.bitrate_kbps,
        level: args.level,
        ..Quality::default()
    };
    let duration = args.seconds.map(Duration::from_secs);

    if args.headless {
        let seconds = duration.unwrap_or(Duration::from_secs(10));
        let mut media = MacMedia::new(None, true);
        session.remote().set_quality(asked);
        let queue = media.sound.queue();
        let (result, heard) = std::thread::scope(|scope| {
            let listener = scope.spawn(|| media::listen(&queue, seconds));
            let result = session.run(Some(seconds), &AtomicBool::new(false), None, &mut media);
            (result, listener.join().unwrap_or_default())
        });
        match result {
            Ok(s) => {
                println!(
                    "frames={} keyframes={} decoded={} decode_errors={} skipped={} lost={} audio_packets={} audio_peak={} video_bytes={} size={}x{} rtt_us={}",
                    s.frames, s.keyframes, s.decoded, s.decode_errors, s.skipped, s.lost,
                    s.audio_packets, media.sound.take_peak(), s.bytes, s.width, s.height, s.rtt_us
                );
                println!("audio_hidden={} {heard}", media.sound.concealed());
                if s.taken_over {
                    println!("another client has taken over");
                }
                log::debug!("made and here, in us: {:?}", media.timing);
                // The first second is spent on finding the right rate.
                println!("{}", media::evenness(media.timing.get(60..).unwrap_or(&[])));
                if s.decoded == 0 {
                    std::process::exit(1);
                }
            }
            Err(e) => fail(&e),
        }
        return;
    }
    let host = Host {
        name: addr.to_string(),
        address: addr.to_string(),
        key: key.unwrap_or_default(),
    };
    let chosen = gui::chosen_quality();
    let quality = if asked == Quality::default() {
        chosen
    } else {
        Quality {
            own_pointer: chosen.own_pointer,
            ..asked
        }
    };
    if let Err(e) = stream(session, &host, codec, quality, args.fullscreen, duration) {
        fail(&e);
    }
}

/// The app: pick a PC, stream it, come back to the list.
fn host_list(codec: sr_core::Codec, fullscreen: bool) {
    let mut message = String::new();
    while let Some((host, session)) = connect::choose(codec, &message) {
        let quality = gui::chosen_quality();
        message = match stream(session, &host, codec, quality, fullscreen, None) {
            Ok(End::Here) => String::new(),
            Ok(End::TakenOver) => format!(
                "{} ist jetzt mit einem anderen Gerät verbunden. „Übernehmen“ holt das Bild zurück.",
                host.name
            ),
            Ok(End::There) => {
                format!("{} hat die Sitzung beendet. Der Grund steht im Host-Fenster.", host.name)
            }
            Err(e) => explain(&e, &host),
        };
    }
}

/// Who has ended a stream: the user, the host, or another device that has taken over.
enum End {
    Here,
    There,
    TakenOver,
}

/// Show a host in a window until either side ends it, across short breaks of
/// the network.
fn stream(
    session: Session,
    host: &Host,
    codec: sr_core::Codec,
    quality: Quality,
    fullscreen: bool,
    duration: Option<Duration>,
) -> sr_core::Result<End> {
    // The window owns the main thread; the network runs beside it.
    let (tx, rx) = mpsc::channel();
    let desk = Arc::new(gui::Desk::new(quality));
    let stop = Arc::new(AtomicBool::new(false));
    // Nothing is ever sent: the channel breaks when the network thread is done.
    let (alive, done) = mpsc::channel::<()>();
    let net = {
        let (stop, desk, host) = (Arc::clone(&stop), Arc::clone(&desk), host.clone());
        std::thread::spawn(move || {
            let _alive = alive;
            let mut session = session;
            let result = loop {
                let mut media = MacMedia::new(Some(desk.screen()), false);
                desk.attach(
                    &session,
                    Arc::clone(&media.decoding_us),
                    media.sound.queue(),
                );
                let result = session.run(duration, &stop, Some(&rx), &mut media);
                desk.detach();
                match &result {
                    Err(e) if may_return(e) => log::info!("{e}: connecting again"),
                    _ => break result,
                }
                gui::say(&format!(
                    "Verbindung zu {} verloren. Verbinde neu …",
                    host.name
                ));
                match reconnect(&host, codec, &stop) {
                    Ok(again) => session = again,
                    // Somebody else has it now.
                    Err(e) if e.is_busy() => break Err(e),
                    Err(_) => break result,
                }
                // What was typed meanwhile was meant for a picture that stood still.
                while rx.try_recv().is_ok() {}
            };
            gui::quit();
            result
        })
    };
    // Ends the session and gives it a moment to say goodbye.
    let end = || {
        stop.store(true, Ordering::Release);
        desk.wake();
        let _ = done.recv_timeout(Duration::from_millis(500));
    };
    gui::run(
        &format!("Fernlicht - {}", host.name),
        fullscreen,
        tx,
        Arc::clone(&desk),
        &end,
    );
    end();
    match net.join() {
        Ok(result) => result.map(
            |summary| match (summary.taken_over, summary.ended_by_host) {
                (true, _) => End::TakenOver,
                (_, true) => End::There,
                _ => End::Here,
            },
        ),
        Err(_) => Err(sr_core::Error::platform("network thread crashed")),
    }
}

fn fail(e: &sr_core::Error) -> ! {
    if e.is_timeout() {
        eprintln!("srclient: no answer from the host (wrong address, busy, or it needs --key)");
    } else {
        eprintln!("srclient: {e}");
    }
    std::process::exit(1);
}
