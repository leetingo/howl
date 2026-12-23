//! What the handlers leave for the loop and the front end, in the order
//! they left it.

use howl_proto::ClientMsg;

use super::Out;
use crate::store::Write;
use crate::view::{Added, ServerKey, Update};

pub(super) struct Fx {
    out: Vec<Out>,
    /// Answers for the front end, which come once each.
    answers: Vec<Update>,
    /// The answers to `Model::add_sticker`, each with its job's number.
    added: Vec<(u64, Added)>,
    /// What to keep, in order, since the last `take_writes`.
    writes: Vec<Write>,
    servers: bool,
    stickers: bool,
    chats: Vec<ServerKey>,
    members: Vec<ServerKey>,
}

impl Fx {
    pub(super) fn new() -> Self {
        Self {
            out: Vec::new(),
            answers: Vec::new(),
            added: Vec::new(),
            writes: Vec::new(),
            servers: true,
            stickers: true,
            chats: Vec::new(),
            members: Vec::new(),
        }
    }

    pub(super) fn out(&mut self, out: Out) {
        self.out.push(out);
    }

    pub(super) fn extend(&mut self, out: impl IntoIterator<Item = Out>) {
        self.out.extend(out);
    }

    pub(super) fn send(&mut self, key: ServerKey, msg: ClientMsg) {
        self.out.push(Out::Send(key, msg));
    }

    pub(super) fn answer(&mut self, answer: Update) {
        self.answers.push(answer);
    }

    pub(super) fn answers(&mut self, answers: impl IntoIterator<Item = Update>) {
        self.answers.extend(answers);
    }

    pub(super) fn added(&mut self, job: u64, added: Added) {
        self.added.push((job, added));
    }

    pub(super) fn write(&mut self, write: Write) {
        self.writes.push(write);
    }

    pub(super) fn writes(&mut self, writes: impl IntoIterator<Item = Write>) {
        self.writes.extend(writes);
    }

    pub(super) fn server_changed(&mut self) {
        self.servers = true;
    }

    pub(super) fn stickers_changed(&mut self) {
        self.stickers = true;
    }

    pub(super) fn chat_changed(&mut self, key: ServerKey) {
        self.chats.push(key);
    }

    pub(super) fn chats_changed(&mut self, keys: impl IntoIterator<Item = ServerKey>) {
        self.chats.extend(keys);
    }

    pub(super) fn members_changed(&mut self, key: ServerKey) {
        self.members.push(key);
    }

    pub(super) fn take_out(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.out)
    }

    pub(super) fn take_writes(&mut self) -> Vec<Write> {
        std::mem::take(&mut self.writes)
    }

    pub(super) fn take_answers(&mut self) -> Vec<Update> {
        std::mem::take(&mut self.answers)
    }

    pub(super) fn take_added(&mut self) -> Vec<(u64, Added)> {
        std::mem::take(&mut self.added)
    }

    pub(super) fn take_servers_changed(&mut self) -> bool {
        std::mem::take(&mut self.servers)
    }

    pub(super) fn take_stickers_changed(&mut self) -> bool {
        std::mem::take(&mut self.stickers)
    }

    /// The servers whose chat may have changed, once each.
    pub(super) fn take_chats(&mut self) -> Vec<ServerKey> {
        once_each(std::mem::take(&mut self.chats))
    }

    /// The servers whose member list may have changed, once each.
    pub(super) fn take_members(&mut self) -> Vec<ServerKey> {
        once_each(std::mem::take(&mut self.members))
    }
}

fn once_each(mut keys: Vec<ServerKey>) -> Vec<ServerKey> {
    keys.sort_by_key(|k| k.0);
    keys.dedup();
    keys
}
