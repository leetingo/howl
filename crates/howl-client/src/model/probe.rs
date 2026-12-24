//! The handshakes that learn the key at an address, for `AddAddress` and
//! `TrustAgain`.

use howl_proto::dial_addr;

use super::Out;
use super::fx::Fx;
use crate::view::{Failure, ServerKey, Update};

#[derive(Default)]
pub(super) struct Probes(Vec<Probe>);

pub(super) struct Probe {
    request: u64,
    pub(super) addr: String,
    /// The channel to enter once joined.
    pub(super) channel: Option<String>,
    /// The name to give as `Action::JoinName` once the key is known.
    pub(super) name: Option<String>,
    /// The server trusted again, forgotten once another key is proved.
    pub(super) replaces: Option<ServerKey>,
}

impl Probes {
    pub(super) fn add(
        &mut self,
        request: u64,
        addr: &str,
        channel: Option<String>,
        name: Option<String>,
        fx: &mut Fx,
    ) {
        match dial_addr(addr) {
            Some(addr) => self.start(request, addr, channel, name, None, fx),
            None => fx.answer(Update::Added {
                request,
                server: Err(Failure::Unreachable),
            }),
        }
    }

    /// Learns the key of `server` again, at its address, if it is saved.
    pub(super) fn trust_again(
        &mut self,
        request: u64,
        server: ServerKey,
        addr: Option<String>,
        name: Option<String>,
        fx: &mut Fx,
    ) {
        match addr {
            Some(addr) => self.start(request, addr, None, name, Some(server), fx),
            None => fx.answer(Update::Added {
                request,
                server: Err(Failure::Unreachable),
            }),
        }
    }

    fn start(
        &mut self,
        request: u64,
        addr: String,
        channel: Option<String>,
        name: Option<String>,
        replaces: Option<ServerKey>,
        fx: &mut Fx,
    ) {
        fx.out(Out::Probe {
            request,
            addr: addr.clone(),
        });
        self.0.push(Probe {
            request,
            addr,
            channel,
            name,
            replaces,
        });
    }

    /// The handshake `request` answers, once.
    pub(super) fn take(&mut self, request: u64) -> Option<Probe> {
        let at = self.0.iter().position(|p| p.request == request)?;
        Some(self.0.swap_remove(at))
    }
}
