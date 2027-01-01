//! A small client for the PulseAudio native protocol, which PipeWire speaks too. Used instead of libpulse, which
//! brings a dozen libraries and a second thread.
//!
//! A packet is a 20-byte header and a list of tagged values. We announce protocol version 13 (2008), because the
//! answers of later versions only add fields Mixdial has no use for, and servers keep to what the client announced.
use std::collections::HashMap;
use std::env;
use std::io::{self, IoSlice, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, UCred, sendmsg};
use rustix::process::{getgid, getpid, getuid};

const VERSION: u32 = 13;
const NONE: u32 = u32::MAX;
const TIMEOUT: Duration = Duration::from_secs(5);

// from pulsecore/native-common.h
const ERROR: u32 = 0;
const REPLY: u32 = 2;
const AUTH: u32 = 8;
const SET_CLIENT_NAME: u32 = 9;
const GET_SERVER_INFO: u32 = 20;
const GET_SINK_INFO: u32 = 21;
const GET_SINK_INFO_LIST: u32 = 22;
const GET_MODULE_INFO_LIST: u32 = 26;
const SUBSCRIBE: u32 = 35;
const SET_SINK_VOLUME: u32 = 36;
const SET_SINK_MUTE: u32 = 39;
const LOAD_MODULE: u32 = 51;
const UNLOAD_MODULE: u32 = 52;
const SUBSCRIBE_EVENT: u32 = 66;

/// How many values describe one item in version 13.
const SINK_VALUES: usize = 15;
const MODULE_VALUES: usize = 5;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Text(String),
    Number(u32),
    Bool(bool),
    Volume(Vec<u32>),
    Skipped,
}

impl Value {
    fn text(&self) -> String {
        if let Value::Text(s) = self { s.clone() } else { String::new() }
    }

    fn number(&self) -> u32 {
        if let Value::Number(n) = self { *n } else { NONE }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sink {
    pub name: String,
    pub description: String,
    /// In percent. Can be above 100.
    pub volume: u32,
    pub muted: bool,
    channels: u8,
}

pub struct Module {
    pub index: u32,
    pub name: String,
    pub argument: String,
}

/// Cuts tagged values off the front of a packet.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(count)?;
        self.0 = tail;
        Some(head)
    }

    fn byte(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }

    fn string(&mut self) -> Option<String> {
        let end = self.0.iter().position(|&b| b == 0)?;
        let text = String::from_utf8_lossy(&self.0[..end]).into_owned();
        self.take(end + 1)?;
        Some(text)
    }

    fn value(&mut self) -> Option<Value> {
        Some(match self.byte()? {
            b't' => Value::Text(self.string()?),
            b'L' => Value::Number(self.u32()?),
            b'1' => Value::Bool(true),
            b'0' => Value::Bool(false),
            b'v' => {
                let count = self.byte()?;
                Value::Volume((0..count).map(|_| self.u32()).collect::<Option<_>>()?)
            }
            b'P' => {
                // key, length and data until an empty string
                while let Value::Text(_) = self.value()? {
                    self.value()?;
                    self.value()?;
                }
                Value::Skipped
            }
            tag => {
                let size = match tag {
                    b'N' => 0,                      // empty string
                    b'B' => 1,                      // byte
                    b'V' => 4,                      // one volume
                    b'a' => 6,                      // sample format
                    b'R' | b'r' | b'U' | b'T' => 8, // 64 bits and times
                    b'm' => self.byte()? as usize,  // channel map
                    b'x' => self.u32()? as usize,   // blob
                    _ => return None,
                };
                self.take(size)?;
                Value::Skipped
            }
        })
    }
}

fn parse(data: &[u8]) -> Option<Vec<Value>> {
    let mut reader = Reader(data);
    let mut values = Vec::new();
    while !reader.0.is_empty() {
        values.push(reader.value()?);
    }
    Some(values)
}

/// Builds the tagged values of a request.
#[derive(Default)]
struct Body(Vec<u8>);

impl Body {
    fn number(mut self, n: u32) -> Self {
        self.0.push(b'L');
        self.0.extend(n.to_be_bytes());
        self
    }

    fn text(mut self, s: &str) -> Self {
        self.0.push(b't');
        self.0.extend(s.bytes().filter(|&b| b != 0));
        self.0.push(0);
        self
    }

    fn blob(mut self, data: &[u8]) -> Self {
        self.0.push(b'x');
        self.0.extend((data.len() as u32).to_be_bytes());
        self.0.extend(data);
        self
    }

    fn bool(mut self, on: bool) -> Self {
        self.0.push(if on { b'1' } else { b'0' });
        self
    }

    fn volume(mut self, channels: u8, value: u32) -> Self {
        self.0.extend([b'v', channels]);
        (0..channels).for_each(|_| self.0.extend(value.to_be_bytes()));
        self
    }

    fn properties(mut self, pairs: &[(&str, &str)]) -> Self {
        self.0.push(b'P');
        for (key, value) in pairs {
            let data = [value.as_bytes(), b"\0"].concat();
            self = self.text(key).number(data.len() as u32).blob(&data);
        }
        self.0.push(b'N');
        self
    }
}

struct Connection {
    stream: UnixStream,
    next_tag: u32,
}

impl Connection {
    fn open() -> io::Result<Self> {
        let stream = UnixStream::connect(socket_path().ok_or(io::ErrorKind::NotFound)?)?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        Ok(Connection { stream, next_tag: 0 })
    }

    fn send(&mut self, command: u32, body: Body) -> io::Result<u32> {
        let tag = self.next_tag;
        self.next_tag = tag.wrapping_add(1);
        let payload = [Body::default().number(command).number(tag).0, body.0].concat();
        let mut packet = Vec::with_capacity(20 + payload.len());
        for word in [payload.len() as u32, NONE, 0, 0, 0] {
            packet.extend(word.to_be_bytes());
        }
        packet.extend(payload);
        // PulseAudio lets its own user in without the cookie, but only reliably if we say who we are
        let sent = if command == AUTH { self.send_with_user(&packet)? } else { 0 };
        self.stream.write_all(&packet[sent..])?;
        Ok(tag)
    }

    fn send_with_user(&self, data: &[u8]) -> io::Result<usize> {
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmCredentials(1))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        let user = UCred { pid: getpid(), uid: getuid(), gid: getgid() };
        control.push(SendAncillaryMessage::ScmCredentials(user));
        Ok(sendmsg(&self.stream, &[IoSlice::new(data)], &mut control, SendFlags::NOSIGNAL)?)
    }

    /// The next packet: command, tag and the rest.
    fn receive(&mut self) -> io::Result<(u32, u32, Vec<Value>)> {
        let mut header = [0; 20];
        self.stream.read_exact(&mut header)?;
        let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        if length > 16 << 20 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut payload = vec![0; length as usize];
        self.stream.read_exact(&mut payload)?;
        let mut values = parse(&payload).ok_or(io::ErrorKind::InvalidData)?;
        if values.len() < 2 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let rest = values.split_off(2);
        Ok((values[0].number(), values[1].number(), rest))
    }

    fn has_input(&self) -> bool {
        let mut fds = [PollFd::new(&self.stream, PollFlags::IN)];
        poll(&mut fds, Some(&Timespec::default())).is_ok_and(|ready| ready > 0)
    }
}

// ponytail: local sockets only, no tcp: servers, client.conf or autospawn; every desktop since 2020 uses the default
fn socket_path() -> Option<PathBuf> {
    if let Ok(server) = env::var("PULSE_SERVER") {
        // "unix:/path", or a list that may have {machine id} in front of an address
        return server.split_whitespace().find_map(|word| {
            let address = word.rsplit('}').next()?;
            let path = address.strip_prefix("unix:").unwrap_or(address);
            path.starts_with('/').then(|| path.into())
        });
    }
    Some(PathBuf::from(env::var_os("XDG_RUNTIME_DIR")?).join("pulse/native"))
}

/// PulseAudio wants this file's content from us. PipeWire does not care.
fn cookie() -> Vec<u8> {
    let home = env::home_dir().unwrap_or_default();
    [
        env::var_os("PULSE_COOKIE").map(PathBuf::from),
        Some(crate::settings::config_dir().join("pulse/cookie")),
        Some(home.join(".pulse-cookie")),
    ]
    .into_iter()
    .flatten()
    .find_map(|path| std::fs::read(path).ok().filter(|data| data.len() == 256))
    .unwrap_or_else(|| vec![0; 256])
}

/// What the server told us without being asked.
#[derive(Default, Clone, Copy, PartialEq, Debug)]
pub struct Changes {
    /// Outputs, modules or the default output came, went or changed.
    pub outputs: bool,
    /// The volume or mute state of an output changed.
    pub levels: bool,
}

/// Talks to the audio server, connecting when needed. While the server is away every call does nothing.
pub struct Pulse {
    connection: Option<Connection>,
    subscribe: bool,
    changes: Changes,
    /// Channel counts, so a dial step needs no question first.
    channels: HashMap<String, u8>,
}

impl Pulse {
    /// With `subscribe`, [`Pulse::fd`] becomes readable when something changes on the server.
    pub fn new(subscribe: bool) -> Self {
        Pulse { connection: None, subscribe, changes: Changes::default(), channels: HashMap::new() }
    }

    pub fn fd(&self) -> Option<BorrowedFd<'_>> {
        self.connection.as_ref().map(|c| c.stream.as_fd())
    }

    /// Whether changes arrived while we waited for an answer. The file descriptor does not show those.
    pub fn has_changes(&self) -> bool {
        self.changes != Changes::default()
    }

    /// Read whatever has arrived, without waiting, and say what changed since the last call.
    pub fn take_changes(&mut self) -> Changes {
        while self.connection.as_ref().is_some_and(Connection::has_input) {
            if self.receive().is_none() {
                self.changes.outputs = true;
            }
        }
        std::mem::take(&mut self.changes)
    }

    /// Like take_changes, but the changes stay for it. Notices a server that restarted.
    fn drain(&mut self) {
        let changes = self.take_changes();
        self.changes = changes;
    }

    fn receive(&mut self) -> Option<(u32, u32, Vec<Value>)> {
        match self.connection.as_mut()?.receive() {
            Ok((SUBSCRIBE_EVENT, _, values)) => {
                // facility in the low bits, 0 is an output; then new, change or remove
                if values.first().map(Value::number).unwrap_or(0) & 0x3f == 0x10 {
                    self.changes.levels = true;
                } else {
                    self.changes.outputs = true;
                }
                Some((SUBSCRIBE_EVENT, NONE, values))
            }
            Ok(packet) => Some(packet),
            Err(_) => {
                self.connection = None;
                None
            }
        }
    }

    fn connect(&mut self) -> Option<()> {
        self.drain();
        if self.connection.is_some() {
            return Some(());
        }
        self.channels.clear();
        self.connection = Some(Connection::open().ok()?);
        let hello = self
            .ask_connected(AUTH, Body::default().number(VERSION).blob(&cookie()))
            .and_then(|_| {
                let name = Body::default().properties(&[("application.name", "Mixdial")]);
                self.ask_connected(SET_CLIENT_NAME, name)
            })
            .and_then(|_| {
                if !self.subscribe {
                    return Some(vec![]);
                }
                self.ask_connected(SUBSCRIBE, Body::default().number(0x91)) // outputs, modules, server
            });
        if hello.is_none() {
            self.connection = None;
        }
        hello.map(|_| ())
    }

    /// Queue a request without waiting for the answer.
    fn send(&mut self, command: u32, body: Body) -> Option<u32> {
        match self.connection.as_mut()?.send(command, body) {
            Ok(tag) => Some(tag),
            Err(_) => {
                self.connection = None;
                None
            }
        }
    }

    fn ask_connected(&mut self, command: u32, body: Body) -> Option<Vec<Value>> {
        let sent = self.send(command, body)?;
        loop {
            match self.receive()? {
                (REPLY, tag, values) if tag == sent => return Some(values),
                (ERROR, tag, _) if tag == sent => return None,
                _ => {} // an event, or the answer to something we did not wait for
            }
        }
    }

    fn ask(&mut self, command: u32, body: Body) -> Option<Vec<Value>> {
        self.connect()?;
        self.ask_connected(command, body)
    }

    fn read_sinks(&mut self, values: Option<Vec<Value>>) -> Vec<Sink> {
        let sinks: Vec<Sink> = values
            .unwrap_or_default()
            .as_chunks::<SINK_VALUES>()
            .0
            .iter()
            .filter_map(|v| {
                let Value::Volume(volume) = &v[6] else { return None };
                let (name, description) = (v[1].text(), v[2].text());
                Some(Sink {
                    description: if description.is_empty() { name.clone() } else { description },
                    name,
                    volume: ((*volume.first()? as u64 * 100 + 32768) / 65536) as u32,
                    muted: v[7] == Value::Bool(true),
                    channels: volume.len() as u8,
                })
            })
            .collect();
        self.channels.extend(sinks.iter().map(|s| (s.name.clone(), s.channels)));
        sinks
    }

    pub fn sinks(&mut self) -> Vec<Sink> {
        let values = self.ask(GET_SINK_INFO_LIST, Body::default());
        self.read_sinks(values)
    }

    pub fn sink(&mut self, name: &str) -> Option<Sink> {
        let values = self.ask(GET_SINK_INFO, Body::default().number(NONE).text(name));
        self.read_sinks(values).pop()
    }

    pub fn modules(&mut self) -> Option<Vec<Module>> {
        let values = self.ask(GET_MODULE_INFO_LIST, Body::default())?;
        let read =
            |v: &[Value; MODULE_VALUES]| Module { index: v[0].number(), name: v[1].text(), argument: v[2].text() };
        Some(values.as_chunks().0.iter().map(read).collect())
    }

    /// The name of the default output. None while there is no server.
    pub fn default_sink(&mut self) -> Option<String> {
        self.ask(GET_SERVER_INFO, Body::default())?.get(5).map(Value::text)
    }

    pub fn load_module(&mut self, name: &str, argument: &str) {
        self.ask(LOAD_MODULE, Body::default().text(name).text(argument));
    }

    pub fn unload_module(&mut self, index: u32) {
        self.ask(UNLOAD_MODULE, Body::default().number(index));
    }

    /// Ask for channel counts again: an output can come back with another number.
    pub fn forget_channels(&mut self) {
        self.channels.clear();
    }

    pub fn set_volume(&mut self, sink: &str, percent: u32) {
        if self.connect().is_none() {
            return;
        }
        let known = self.channels.get(sink).copied();
        let Some(channels) = known.or_else(|| self.sink(sink).map(|s| s.channels)) else {
            return; // no such output
        };
        let body = Body::default().number(NONE).text(sink).volume(channels, 65536 * percent.min(100) / 100);
        self.send(SET_SINK_VOLUME, body);
    }

    pub fn set_mute(&mut self, sink: &str, on: bool) {
        if self.connect().is_some() {
            self.send(SET_SINK_MUTE, Body::default().number(NONE).text(sink).bool(on));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_survive_a_round_trip() {
        let body = Body::default().number(7).text("a b").bool(true).volume(2, 65536);
        let body = body.properties(&[("k", "v")]).blob(b"xyz").number(9);
        let values = parse(&body.0).unwrap();
        let expected = [
            Value::Number(7),
            Value::Text("a b".into()),
            Value::Bool(true),
            Value::Volume(vec![65536; 2]),
            Value::Skipped,
            Value::Skipped,
            Value::Number(9),
        ];
        assert_eq!(values, expected);
        for cut in 1..body.0.len() {
            parse(&body.0[..cut]); // a short packet is refused or shorter, never a panic
        }
        assert_eq!(parse(b"?"), None);
    }
}
