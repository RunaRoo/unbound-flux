//! Small protocol-747 NetElement tree. Field order is supplied by the owning
//! Vanilla-compatible component; this module only implements wire framing.
use crate::network::protocol::data_stream::DataWriter;
use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, Clone, PartialEq)]
pub enum NetState {
    Scalar(Arc<[u8]>),
    Signal {
        sequence: u64,
        events: Arc<[(u64, i32)]>,
    },
    Map(Arc<[u8]>),
    Dynamic(Arc<[u8]>),
    Group(Vec<NetState>),
    Elements(BTreeMap<u64, NetState>),
    Animator {
        config: Arc<[u8]>,
        state: Box<NetState>,
    },
    /// `ToolUser::NetItem`: ItemDescriptor plus, for NetElement items
    /// (ActiveItem), the item's own NetElement group.
    NetItem {
        descriptor: Arc<[u8]>,
        item: Option<Box<NetState>>,
    },
}
impl NetState {
    pub fn scalar(bytes: Vec<u8>) -> Self {
        Self::Scalar(bytes.into())
    }
    fn write_store(&self, out: &mut Vec<u8>) {
        match self {
            Self::Signal { .. } => {}
            Self::Scalar(v) | Self::Map(v) | Self::Dynamic(v) => out.extend_from_slice(v),
            Self::Group(fields) => {
                for field in fields {
                    field.write_store(out);
                }
            }
            Self::NetItem { descriptor, item } => {
                out.extend_from_slice(descriptor);
                if let Some(item) = item { item.write_store(out); }
            }
            Self::Animator { config, state } => {
                out.extend_from_slice(config);
                state.write_store(out);
            }
            Self::Elements(elements) => {
                out.extend(bytes(|w| w.write_vlq_u64(elements.len() as u64)));
                for (id, state) in elements {
                    out.extend(bytes(|w| {
                        w.write_vlq_u64(*id);
                        w.write_bytes(&state.store());
                    }));
                }
            }
        }
    }
    pub fn store(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        self.write_store(&mut bytes);
        bytes
    }
    pub fn full(&self) -> Vec<u8> {
        let mut bytes = vec![1];
        self.write_store(&mut bytes);
        bytes
    }
    /// None means no changed fields. Singleton groups have no index framing.
    pub fn delta(&self, previous: &Self) -> Option<Vec<u8>> {
        if self == previous {
            return None;
        }
        match (self, previous) {
            // NetItem::writeNetDelta: 1 descriptor [2 item store] | 3 item
            // delta, terminated by 0.
            (Self::NetItem { descriptor, item }, Self::NetItem { descriptor: old_descriptor, item: old_item }) => {
                let mut out = Vec::new();
                let same_item = descriptor == old_descriptor && item.is_some() == old_item.is_some();
                if !same_item {
                    out.push(1);
                    out.extend_from_slice(descriptor);
                    if let Some(item) = item {
                        out.push(2);
                        out.extend(item.store());
                    }
                } else if let (Some(item), Some(old)) = (item, old_item) {
                    if let Some(delta) = item.delta(old) {
                        out.push(3);
                        out.extend(delta);
                    }
                }
                if out.is_empty() { None } else { out.push(0); Some(out) }
            }
            (Self::Animator { state, .. }, Self::Animator { state: old, .. }) => state.delta(old),
            (Self::Elements(elements), Self::Elements(old)) => {
                if !elements.keys().eq(old.keys())
                    || elements.iter().any(|(id, s)| !s.same_schema(&old[id]))
                {
                    let mut out = vec![1];
                    self.write_store(&mut out);
                    return Some(out);
                }
                let mut out = vec![0];
                for (id, state) in elements {
                    if let Some(delta) = state.delta(&old[id]) {
                        out.extend(bytes(|w| w.write_vlq_u64(id + 1)));
                        out.extend(delta);
                    }
                }
                if out.len() == 1 {
                    None
                } else {
                    out.push(0);
                    Some(out)
                }
            }
            (Self::Signal { events, .. }, Self::Signal { sequence, .. }) => {
                let events = events
                    .iter()
                    .filter(|(id, _)| id > sequence)
                    .collect::<Vec<_>>();
                if events.is_empty() {
                    None
                } else {
                    Some(bytes(|w| {
                        w.write_vlq_u64(events.len() as u64);
                        for (_, signal) in events {
                            w.write_i32(*signal);
                        }
                    }))
                }
            }
            (Self::Group(fields), Self::Group(old)) if fields.len() == old.len() => {
                if fields.len() == 1 {
                    return fields[0].delta(&old[0]);
                }
                let mut out = Vec::new();
                for (i, (field, old)) in fields.iter().zip(old).enumerate() {
                    if let Some(delta) = field.delta(old) {
                        out.extend(bytes(|w| w.write_vlq_u64(i as u64 + 1)));
                        out.extend(delta);
                    }
                }
                if out.is_empty() {
                    None
                } else {
                    out.push(0);
                    Some(out)
                }
            }
            (Self::Map(_), _) => {
                let mut b = vec![1];
                b.extend(self.store());
                b.push(0);
                Some(b)
            }
            (Self::Dynamic(_), _) => {
                let mut b = vec![1];
                b.extend(self.store());
                Some(b)
            }
            _ => Some(self.store()),
        }
    }
    fn same_schema(&self, previous: &Self) -> bool {
        match (self, previous) {
            (
                Self::Animator { config, state },
                Self::Animator {
                    config: old,
                    state: old_state,
                },
            ) => config == old && state.same_schema(old_state),
            (Self::Group(a), Self::Group(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.same_schema(b))
            }
            _ => std::mem::discriminant(self) == std::mem::discriminant(previous),
        }
    }
    pub fn top_delta(&self, previous: &Self) -> Option<Vec<u8>> {
        if !self.same_schema(previous) {
            return Some(self.full());
        }
        self.delta(previous).map(|d| {
            let mut b = vec![0];
            b.extend(d);
            b
        })
    }
}
pub fn bytes(f: impl FnOnce(&mut DataWriter)) -> Vec<u8> {
    let mut w = DataWriter::new();
    f(&mut w);
    w.into_inner()
}
pub fn boolean(v: bool) -> NetState {
    NetState::scalar(vec![u8::from(v)])
}
pub fn float(v: f32) -> NetState {
    NetState::scalar(bytes(|w| w.write_f32(v)))
}
pub fn uint(v: u64) -> NetState {
    NetState::scalar(bytes(|w| w.write_vlq_u64(v)))
}
pub fn string(v: &str) -> NetState {
    NetState::scalar(bytes(|w| w.write_string(v)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_delta_and_singleton_group_framing() {
        let old = NetState::Group(vec![boolean(false), NetState::Group(vec![uint(2)])]);
        let new = NetState::Group(vec![boolean(false), NetState::Group(vec![uint(3)])]);
        assert_eq!(new.top_delta(&old), Some(vec![0, 2, 3, 0]));
        assert_eq!(new.full(), vec![1, 0, 3]);
        assert!(new.top_delta(&new).is_none());
    }
    #[test]
    fn dynamic_animator_delta_preserves_signals_and_omits_config_prefix() {
        let element = |sequence, events| {
            NetState::Elements(BTreeMap::from([(
                1,
                NetState::Animator {
                    config: Arc::from([1, 1, b'a']),
                    state: Box::new(NetState::Group(vec![
                        uint(0),
                        NetState::Signal { sequence, events },
                    ])),
                },
            )]))
        };
        let before = element(0, Arc::from([]));
        let after = element(1, Arc::from([(1, 0)]));
        assert_eq!(before.store(), after.store());
        assert_eq!(
            after.delta(&before),
            Some(vec![0, 2, 2, 1, 0, 0, 0, 0, 0, 0])
        );
        assert!(after.delta(&after).is_none());
    }
}
