//! Lets the stream go before other traffic on the Wi-Fi.
//!
//! A router sends packets that are marked as video first, so that a download on another
//! device does not hold them up. A socket marks its packets once it has been told to, but
//! not on Windows: that ignores it without a word and wants to be asked through
//! `qwave.dll`, for one destination at a time. Some editions lack it, so it is looked for
//! at run time.

use std::io;
use std::net::{SocketAddr, UdpSocket};

/// While it exists, what a socket sends to its peer goes first. Not to be kept for longer
/// than the socket.
pub struct Lane(imp::Lane);

impl Lane {
    /// Get ready in the background, since that may take a moment.
    pub fn prepare() {
        imp::prepare();
    }

    /// Mark what `socket` sends to `peer`, with this TOS byte if there is a choice.
    pub fn open(socket: &UdpSocket, peer: SocketAddr, tos: u8) -> io::Result<Lane> {
        imp::Lane::open(socket, peer, tos).map(Lane)
    }

    /// The peer is at another address now.
    pub fn follow(&self, peer: SocketAddr) -> io::Result<()> {
        self.0.follow(peer)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub struct Lane;

    pub fn prepare() {}

    impl Lane {
        pub fn open(socket: &UdpSocket, _: SocketAddr, tos: u8) -> io::Result<Lane> {
            crate::socket::mark(&socket2::SockRef::from(socket), tos)?;
            Ok(Lane)
        }

        pub fn follow(&self, _: SocketAddr) -> io::Result<()> {
            Ok(())
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::os::windows::io::AsRawSocket;
    use std::ptr::null_mut;
    use std::sync::{Mutex, OnceLock};

    use windows_sys::core::{s, w};
    use windows_sys::Win32::Foundation::{BOOL, HANDLE};
    use windows_sys::Win32::NetworkManagement::QoS::{
        QOSTrafficTypeAudioVideo, QOS_NON_ADAPTIVE_FLOW, QOS_TRAFFIC_TYPE, QOS_VERSION,
    };
    use windows_sys::Win32::Networking::WinSock::{SOCKADDR, SOCKET};
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
    };

    use super::*;

    type Create = unsafe extern "system" fn(*const QOS_VERSION, *mut HANDLE) -> BOOL;
    type Add = unsafe extern "system" fn(
        HANDLE,
        SOCKET,
        *const SOCKADDR,
        QOS_TRAFFIC_TYPE,
        u32,
        *mut u32,
    ) -> BOOL;
    type Remove = unsafe extern "system" fn(HANDLE, SOCKET, u32, u32) -> BOOL;

    struct Qwave {
        handle: HANDLE,
        add: Add,
        remove: Remove,
    }

    // SAFETY: the handle belongs to the process, any thread may use it.
    unsafe impl Send for Qwave {}
    // SAFETY: see above.
    unsafe impl Sync for Qwave {}

    /// Stays until the program ends.
    static QWAVE: OnceLock<io::Result<Qwave>> = OnceLock::new();

    pub fn prepare() {
        let load = || QWAVE.get_or_init(Qwave::load).is_ok();
        let _ = std::thread::Builder::new()
            .name("sr-lane".into())
            .spawn(load);
    }

    impl Qwave {
        fn load() -> io::Result<Qwave> {
            // The first socket of a program starts up Windows' networking.
            let _ = UdpSocket::bind("127.0.0.1:0");
            // SAFETY: the names end with a zero, the types are those of qos2.h, and nobody
            // unloads the library. `version` and `handle` live through the call.
            unsafe {
                let name = w!("qwave.dll");
                let library = LoadLibraryExW(name, null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
                if library.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let find =
                    |name| GetProcAddress(library, name).ok_or_else(io::Error::last_os_error);
                type Found = unsafe extern "system" fn() -> isize;
                let create = std::mem::transmute::<Found, Create>(find(s!("QOSCreateHandle"))?);
                let add = std::mem::transmute::<Found, Add>(find(s!("QOSAddSocketToFlow"))?);
                let remove =
                    std::mem::transmute::<Found, Remove>(find(s!("QOSRemoveSocketFromFlow"))?);
                let version = QOS_VERSION {
                    MajorVersion: 1,
                    MinorVersion: 0,
                };
                let mut handle = null_mut();
                if create(&version, &mut handle) == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Qwave {
                    handle,
                    add,
                    remove,
                })
            }
        }

        fn get() -> io::Result<&'static Qwave> {
            match QWAVE.get() {
                Some(Ok(qwave)) => Ok(qwave),
                Some(Err(e)) => Err(io::Error::new(e.kind(), e.to_string())),
                None => Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "qwave.dll is not ready",
                )),
            }
        }
    }

    pub struct Lane {
        socket: SOCKET,
        flow: Mutex<Option<u32>>,
    }

    impl Lane {
        pub fn open(socket: &UdpSocket, peer: SocketAddr, _: u8) -> io::Result<Lane> {
            let lane = Lane {
                socket: socket.as_raw_socket() as SOCKET,
                flow: Mutex::default(),
            };
            lane.follow(peer)?;
            Ok(lane)
        }

        pub fn follow(&self, peer: SocketAddr) -> io::Result<()> {
            let qwave = Qwave::get()?;
            self.close();
            let (peer, mut flow) = (socket2::SockAddr::from(peer), 0);
            // Nothing is measured or slowed down with this flag, and the packets differ from
            // others in these marks only.
            // SAFETY: whoever owns the socket keeps it for longer than this; `peer` and
            // `flow` live through the call.
            let added = unsafe {
                (qwave.add)(
                    qwave.handle,
                    self.socket,
                    peer.as_ptr().cast(),
                    QOSTrafficTypeAudioVideo,
                    QOS_NON_ADAPTIVE_FLOW,
                    &mut flow,
                )
            };
            if added == 0 {
                return Err(io::Error::last_os_error());
            }
            *self.flow.lock().unwrap_or_else(|e| e.into_inner()) = Some(flow);
            Ok(())
        }

        fn close(&self) {
            let flow = self.flow.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let (Some(flow), Ok(qwave)) = (flow, Qwave::get()) {
                // Without a socket, it is for all of them.
                // SAFETY: only numbers that came from this library.
                unsafe { (qwave.remove)(qwave.handle, 0, flow, 0) };
            }
        }
    }

    impl Drop for Lane {
        fn drop(&mut self) {
            self.close();
        }
    }
}
