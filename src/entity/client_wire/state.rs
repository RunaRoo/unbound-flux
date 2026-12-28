//! The current full state of a client-master entity, kept as wire bytes.
//! A client sends its full state once and then only changes. Vanilla's server
//! loads both into its slave entity and writes a new full state for whoever
//! enters the World later; here the decoder keeps the bytes of each element.
use crate::network::protocol::data_stream::{DataReader, DataWriter};
use anyhow::Result;
use std::{collections::BTreeMap, mem, ops::{Deref, DerefMut}};

#[derive(Debug, Clone)]
pub enum State {
    /// A value that every change replaces as a whole.
    Value(Box<[u8]>),
    /// NetElementGroup, and the parts of a NetItem.
    Group(Vec<State>),
    /// NetElementMapWrapper: key and value, with the length of the key.
    Map(Vec<(usize, Box<[u8]>)>),
    /// NetElementDynamicGroup.
    Dynamic(BTreeMap<u64, State>),
}
impl Default for State {
    fn default() -> Self { Self::Value(Box::default()) }
}
impl State {
    fn write(&self, w: &mut DataWriter) {
        match self {
            Self::Value(bytes) => w.write_raw(bytes),
            Self::Group(parts) => parts.iter().for_each(|part| part.write(w)),
            Self::Map(entries) => {
                w.write_vlq_u64(entries.len() as u64);
                for (_, entry) in entries {
                    w.write_u8(0); // SetChange
                    w.write_raw(entry);
                }
            }
            Self::Dynamic(elements) => {
                w.write_vlq_u64(elements.len() as u64);
                for (id, element) in elements {
                    let mut store = DataWriter::new();
                    element.write(&mut store);
                    w.write_vlq_u64(*id);
                    w.write_bytes(&store.into_inner());
                }
            }
        }
    }
}

/// A [`DataReader`] that knows the [`State`] of the element being read.
/// Elements with parts of their own take it, change it and `set` it again;
/// anything else is a value and its bytes are kept.
pub struct StateReader<'a> {
    input: DataReader<'a>,
    state: State,
    has_parts: bool,
}
impl<'a> Deref for StateReader<'a> {
    type Target = DataReader<'a>;
    fn deref(&self) -> &Self::Target { &self.input }
}
impl DerefMut for StateReader<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.input }
}
impl<'a> StateReader<'a> {
    pub fn new(input: &'a [u8]) -> Self {
        Self { input: DataReader::new(input), state: State::default(), has_parts: false }
    }
    pub fn finish(self) -> Result<State> {
        self.input.finish()?;
        Ok(self.state)
    }
    pub fn set(&mut self, state: State) {
        self.state = state;
        self.has_parts = true;
    }
    pub fn take_group(&mut self, parts: usize, full: bool) -> Vec<State> {
        match mem::take(&mut self.state) {
            State::Group(old) if !full && old.len() == parts => old,
            _ => vec![State::default(); parts],
        }
    }
    pub fn take_map(&mut self) -> Vec<(usize, Box<[u8]>)> {
        match mem::take(&mut self.state) { State::Map(entries) => entries, _ => Vec::new() }
    }
    pub fn take_dynamic(&mut self) -> BTreeMap<u64, State> {
        match mem::take(&mut self.state) { State::Dynamic(elements) => elements, _ => BTreeMap::new() }
    }
    /// Read one part of the current element.
    pub fn part(&mut self, part: &mut State, read: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        let outer = mem::replace(&mut self.state, mem::take(part));
        self.has_parts = false;
        let start = self.position();
        read(self)?;
        let state = mem::replace(&mut self.state, outer);
        *part = if self.has_parts { state } else { State::Value(self.since(start)) };
        Ok(())
    }
    /// The bytes read since `start`.
    pub fn since(&self, start: usize) -> Box<[u8]> {
        self.slice(start, self.position() - start).into()
    }
    /// The length of the value `read` finds next, without taking it.
    pub fn peek_length(&self, read: fn(&mut DataReader<'_>) -> Result<()>) -> Result<usize> {
        let mut ahead = DataReader::new(self.slice(self.position(), self.remaining()));
        read(&mut ahead)?;
        Ok(ahead.position())
    }
}

/// NetElementTop: a flag for a full state, then the state or its changes.
#[derive(Debug, Clone, Default)]
pub struct CurrentState(Option<State>);
impl CurrentState {
    /// Take one network state. After an error only a full state helps.
    pub fn read<'a>(
        &mut self,
        bytes: &'a [u8],
        read: impl FnOnce(&mut StateReader<'a>, bool) -> Result<()>,
    ) -> Result<()> {
        let before = self.0.take();
        let mut r = StateReader::new(bytes);
        let full = r.read_bool()?;
        let known = full || before.is_some();
        r.state = before.unwrap_or_default();
        read(&mut r, full)?;
        let state = r.finish()?;
        self.0 = known.then_some(state);
        Ok(())
    }
    /// `NetElementTop::writeNetState()` for a client that has no state yet.
    pub fn full(&self) -> Option<Vec<u8>> {
        let state = self.0.as_ref()?;
        let mut w = DataWriter::new();
        w.write_bool(true);
        state.write(&mut w);
        Some(w.into_inner())
    }
}
