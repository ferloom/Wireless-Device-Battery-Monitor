use std::sync::OnceLock;

use windows::Win32::Devices::Bluetooth::{AF_BTH, BTHPROTO_RFCOMM, SOCKADDR_BTH};
use windows::Win32::Networking::WinSock::{
    FD_SET, FIONBIO, SEND_RECV_FLAGS, SO_RCVTIMEO, SO_SNDTIMEO, SOCK_STREAM, SOCKET, SOL_SOCKET, TIMEVAL, WSADATA, WSAEWOULDBLOCK,
    WSAGetLastError, WSAStartup, closesocket, connect, ioctlsocket, recv, select, send, setsockopt, socket,
};
use windows::core::GUID;

pub(super) struct Socket(SOCKET);

impl Socket {
    pub(super) fn connect(addr: u64, service: u128, timeout_ms: u32, connect_timeout_ms: Option<u32>) -> Option<Self> {
        static STARTED: OnceLock<bool> = OnceLock::new();
        if !*STARTED.get_or_init(|| unsafe { WSAStartup(0x0202, &mut WSADATA::default()) } == 0) {
            return None;
        }
        let s = Self(unsafe { socket(AF_BTH as i32, SOCK_STREAM, BTHPROTO_RFCOMM as i32) }.ok()?);
        let timeout = timeout_ms.to_le_bytes();
        unsafe {
            setsockopt(s.0, SOL_SOCKET, SO_RCVTIMEO, Some(&timeout));
            setsockopt(s.0, SOL_SOCKET, SO_SNDTIMEO, Some(&timeout));
        }
        // Port 0 lets Windows find the RFCOMM channel for this service.
        let to = SOCKADDR_BTH { addressFamily: AF_BTH, btAddr: addr, serviceClassId: GUID::from_u128(service), port: 0 };
        if connect_timeout_ms.is_some() && unsafe { ioctlsocket(s.0, FIONBIO, &mut 1) } != 0 {
            return None;
        }
        let connected = unsafe { connect(s.0, (&raw const to).cast(), size_of::<SOCKADDR_BTH>() as i32) } == 0;
        let Some(connect_timeout_ms) = connect_timeout_ms else { return connected.then_some(s) };
        if !connected && (unsafe { WSAGetLastError() } != WSAEWOULDBLOCK || !s.wait_for_connect(connect_timeout_ms)) {
            return None;
        }
        (unsafe { ioctlsocket(s.0, FIONBIO, &mut 0) } == 0).then_some(s)
    }

    fn wait_for_connect(&self, timeout_ms: u32) -> bool {
        let mut writable = FD_SET { fd_count: 1, ..Default::default() };
        writable.fd_array[0] = self.0;
        let mut failed = writable;
        let timeout = TIMEVAL { tv_sec: (timeout_ms / 1000) as i32, tv_usec: ((timeout_ms % 1000) * 1000) as i32 };
        // Winsock reports a successful nonblocking connect in writefds and a failure in exceptfds.
        let ready = unsafe { select(0, None, Some(&mut writable), Some(&mut failed), Some(&timeout)) };
        ready > 0 && writable.fd_count == 1 && failed.fd_count == 0
    }

    pub(super) fn write(&self, bytes: &[u8]) -> Option<()> {
        let written = unsafe { send(self.0, bytes, SEND_RECV_FLAGS(0)) };
        (written == bytes.len() as i32).then_some(())
    }

    pub(super) fn read(&self, bytes: &mut [u8]) -> Option<usize> {
        let n = unsafe { recv(self.0, bytes, SEND_RECV_FLAGS(0)) };
        (n > 0).then_some(n as usize)
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        unsafe { closesocket(self.0) };
    }
}
