//! The part of a client that is the same on every system.
//!
//! A platform supplies the window and its input events, a video decoder
//! ([`Media`]) and, for Joy-Cons, a Bluetooth connection. Everything else is
//! here: finding and remembering hosts, the encrypted session, sound and
//! controllers.

pub mod connect;
pub mod controls;
pub mod course;
pub mod discover;
mod fine;
pub mod health;
pub mod hosts;
pub mod keys;
pub mod line;
mod outbox;
pub mod pacer;
pub mod pointer;
pub mod reach;
pub mod route;
pub mod session;
pub mod sound;
pub mod sps;
pub mod trial;

pub use controls::Controls;
pub use pointer::Pointer;
pub use session::{Cost, Health, Knock, Media, Quality, Remote, Session, Summary};
pub use sound::Sound;
