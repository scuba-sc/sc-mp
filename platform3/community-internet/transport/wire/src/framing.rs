// SPDX-License-Identifier: GPL-3.0-only

use crate::{Counters, Discard};
use bytes::{Bytes, BytesMut};
use std::collections::VecDeque;
use std::time::Duration;
use tokio::time::Instant;

// Public Core wire facts from include/sc_net.h at 764ef7e5f97218c2dfabb0278a3e95e4838c51b2.
// Validate only outer framing. Core alone authenticates its tags and interprets its bodies.
pub(crate) const CORE_MAX: usize = 1400;
const CORE_HEADER: usize = 28;
const CORE_TAG: usize = 16;
const CORE_BODY_MAX: usize = CORE_MAX - CORE_HEADER - CORE_TAG;

pub(crate) fn valid_core(data: &[u8]) -> bool {
    if !(CORE_HEADER..=CORE_MAX).contains(&data.len()) || !data.starts_with(b"SCON") || data[4] != crate::CORE_VERSION {
        return false;
    }
    let tag = match data[5] {
        1..=5 => 0,
        6..=9 => CORE_TAG,
        _ => return false,
    };
    let body = u32::from_le_bytes(data[24..28].try_into().unwrap()) as usize;
    body <= CORE_BODY_MAX && data.len() == CORE_HEADER + body + tag
}

// Consult only the public Core transport header and DATA reliability flag. Authentication,
// channel policy, delivery and retransmissions still belong to Core.
pub(crate) fn latency_sensitive(data: &[u8]) -> bool {
    match data[5] {
        6 => data.len() > CORE_HEADER + CORE_TAG && data[CORE_HEADER] & 1 != 0,
        8 => false, // idle ping
        _ => true,
    }
}

// Epoch is the authenticated QUIC connection; sequences start at 1 in each direction.
// Version (1), index (1), Core length (2, BE), sequence (8, BE), then fragment bytes.
// The Core length uniquely determines whether there is a second fragment and its exact size.
pub(crate) const ENVELOPE_SIZE: usize = 12;
pub(crate) const FRAGMENT_BYTES: usize = 1024;
pub(crate) const FRESHNESS: Duration = Duration::from_millis(250);
pub(crate) const MAX_QUEUED: usize = 32;
pub(crate) const PLAYER_BURST: u64 = 128;
pub(crate) const GATEWAY_BURST: u64 = 512;
const RATE_PER_SECOND: u64 = 256;
// Cover the admitted burst and refill while a fragment is fresh, another freshness
// interval of in-flight skew, and sequence gaps from the queue and Quinn handoff.
const REPLAY_WINDOW: u64 =
    GATEWAY_BURST + 2 * RATE_PER_SECOND * FRESHNESS.as_millis() as u64 / 1000 + MAX_QUEUED as u64 + 1;
// A window that starts mid-word can touch one extra word.
const REPLAY_WORDS: usize = REPLAY_WINDOW.div_ceil(64) as usize + 1;
const INCOMPLETE_MAX: usize = 16;

pub(crate) struct Encoded {
    pub(crate) first: Bytes,
    pub(crate) second: Option<Bytes>,
}

impl Encoded {
    pub(crate) fn new(seq: u64, data: &[u8]) -> Self {
        let split = data.len() > FRAGMENT_BYTES;
        let mut wire = BytesMut::with_capacity(data.len() + ENVELOPE_SIZE * (1 + usize::from(split)));
        for (i, part) in data.chunks(FRAGMENT_BYTES).enumerate() {
            wire.extend_from_slice(&[crate::TUNNEL_VERSION, i as u8]);
            wire.extend_from_slice(&(data.len() as u16).to_be_bytes());
            wire.extend_from_slice(&seq.to_be_bytes());
            wire.extend_from_slice(part);
        }
        let second = split.then(|| wire.split_off(ENVELOPE_SIZE + FRAGMENT_BYTES).freeze());
        Self { first: wire.freeze(), second }
    }
}

struct Fragment {
    seq: u64,
    total: usize,
    index: u8,
    part: Bytes,
}

impl Fragment {
    fn parse(wire: Bytes) -> Option<Self> {
        if wire.len() < ENVELOPE_SIZE || wire[0] != crate::TUNNEL_VERSION {
            return None;
        }
        let index = wire[1];
        let total = usize::from(u16::from_be_bytes([wire[2], wire[3]]));
        let seq = u64::from_be_bytes(wire[4..ENVELOPE_SIZE].try_into().unwrap());
        if seq == 0 || !(CORE_HEADER..=CORE_MAX).contains(&total) {
            return None;
        }
        let expected = match index {
            0 => total.min(FRAGMENT_BYTES),
            1 if total > FRAGMENT_BYTES => total - FRAGMENT_BYTES,
            _ => return None,
        };
        if wire.len() != ENVELOPE_SIZE + expected {
            return None;
        }
        Some(Self { seq, total, index, part: wire.slice(ENVELOPE_SIZE..) })
    }
}

struct Incomplete {
    fragment: Fragment,
    expires: Instant,
}

#[derive(Clone, Copy, Default)]
struct ReplayWord {
    index: u64,
    retired: u64,
}

#[derive(Default)]
struct Replay {
    highest: u64,
    words: [ReplayWord; REPLAY_WORDS],
}

impl Replay {
    fn slot(seq: u64) -> (usize, u64, u64) {
        let index = seq / 64;
        ((index % REPLAY_WORDS as u64) as usize, index, 1 << (seq % 64))
    }

    fn admit(&mut self, seq: u64) -> Result<(), Discard> {
        self.highest = self.highest.max(seq);
        if self.highest - seq >= REPLAY_WINDOW {
            return Err(Discard::FragmentStale);
        }
        let (slot, index, mask) = Self::slot(seq);
        let word = self.words[slot];
        if word.index == index && word.retired & mask != 0 {
            Err(Discard::FragmentDuplicate)
        } else {
            Ok(())
        }
    }

    fn retire(&mut self, seq: u64) {
        if self.highest - seq < REPLAY_WINDOW {
            let (slot, index, mask) = Self::slot(seq);
            let word = &mut self.words[slot];
            if word.index != index {
                *word = ReplayWord { index, retired: 0 };
            }
            word.retired |= mask;
        }
    }
}

// One token per original datagram; the second half of a pending frame uses its first token.
// Fixed-point credit preserves fractional refill across frequent arrivals.
pub(crate) struct Rate {
    credit: u64,
    last: Instant,
    capacity: u64,
}

impl Rate {
    const TOKEN: u64 = 1_000_000_000;
    pub(crate) fn new(now: Instant, burst: u64) -> Self {
        let capacity = burst * Self::TOKEN;
        Self { credit: capacity, last: now, capacity }
    }

    pub(crate) fn accept(&mut self, now: Instant) -> bool {
        let ns = now.duration_since(self.last).as_nanos();
        self.last = now;
        self.credit = (u128::from(self.credit) + u128::from(RATE_PER_SECOND) * ns)
            .min(u128::from(self.capacity)) as u64;
        if self.credit < Self::TOKEN {
            return false;
        }
        self.credit -= Self::TOKEN;
        true
    }
}

pub(crate) struct Reassembly {
    pending: VecDeque<Incomplete>,
    replay: Replay,
    rate: Rate,
    #[cfg(feature = "lab-diagnosis")]
    freshness: Duration,
}

impl Reassembly {
    pub(crate) fn new(now: Instant, burst: u64) -> Self {
        Self {
            pending: VecDeque::with_capacity(INCOMPLETE_MAX),
            replay: Replay::default(),
            rate: Rate::new(now, burst),
            #[cfg(feature = "lab-diagnosis")]
            freshness: FRESHNESS,
        }
    }

    #[cfg(feature = "lab-diagnosis")]
    pub(crate) fn diagnose_with_freshness(&mut self, freshness: Duration) {
        self.freshness = freshness;
    }

    #[cfg(feature = "lab-diagnosis")]
    pub(crate) fn accept_stream(&mut self, now: Instant) -> bool {
        self.rate.accept(now)
    }

    pub(crate) fn len(&self) -> usize {
        self.pending.len()
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.pending.front().map(|item| item.expires)
    }

    pub(crate) fn expire(&mut self, now: Instant, stats: &mut Counters) {
        while self.deadline().is_some_and(|deadline| deadline <= now) {
            let old = self.pending.pop_front().unwrap();
            self.replay.retire(old.fragment.seq);
            stats.discard(Discard::FragmentExpired, 1);
        }
    }

    pub(crate) fn ingest(&mut self, wire: Bytes, now: Instant, stats: &mut Counters) -> Option<Bytes> {
        self.expire(now, stats);
        stats.rx_fragments = stats.rx_fragments.saturating_add(1);
        let Some(fragment) = Fragment::parse(wire) else {
            stats.discard(Discard::FragmentInvalid, 1);
            return None;
        };
        if let Err(reason) = self.replay.admit(fragment.seq) {
            stats.discard(reason, 1);
            return None;
        }
        let frame = if let Some(index) = self.pending.iter().position(|item| item.fragment.seq == fragment.seq) {
            let first_seen = &self.pending[index].fragment;
            if fragment.total != first_seen.total || (fragment.index == first_seen.index && fragment.part != first_seen.part) {
                let _ = self.pending.remove(index);
                self.replay.retire(fragment.seq);
                stats.discard(Discard::FragmentInvalid, 1);
                return None;
            }
            if fragment.index == first_seen.index {
                stats.discard(Discard::FragmentDuplicate, 1);
                return None;
            }
            let prior = self.pending.remove(index).unwrap().fragment;
            let (first, second) = if prior.index == 0 { (prior.part, fragment.part) } else { (fragment.part, prior.part) };
            let mut out = BytesMut::with_capacity(fragment.total);
            out.extend_from_slice(&first);
            out.extend_from_slice(&second);
            out.freeze()
        } else {
            if !self.rate.accept(now) {
                self.replay.retire(fragment.seq);
                stats.discard(Discard::Rate, 1);
                return None;
            }
            if fragment.total > FRAGMENT_BYTES {
                if self.pending.len() == INCOMPLETE_MAX {
                    let old = self.pending.pop_front().unwrap();
                    self.replay.retire(old.fragment.seq);
                    stats.discard(Discard::FragmentFull, 1);
                }
                #[cfg(feature = "lab-diagnosis")]
                let freshness = self.freshness;
                #[cfg(not(feature = "lab-diagnosis"))]
                let freshness = FRESHNESS;
                self.pending.push_back(Incomplete { fragment, expires: now + freshness });
                return None;
            }
            fragment.part
        };
        self.replay.retire(fragment.seq);
        stats.rx_datagrams = stats.rx_datagrams.saturating_add(1);
        if valid_core(&frame) {
            Some(frame)
        } else {
            stats.discard(Discard::Core, 1);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core(len: usize, kind: u8) -> Vec<u8> {
        let mut data = vec![0; len];
        data[..6].copy_from_slice(&[b'S', b'C', b'O', b'N', 1, kind]);
        let tag = if kind >= 6 { CORE_TAG } else { 0 };
        data[24..28].copy_from_slice(&((len - CORE_HEADER - tag) as u32).to_le_bytes());
        data
    }

    #[test]
    fn core_framing_rejects_wrong_prefix_kind_and_size() {
        for kind in 1..=9 {
            let data = core(400, kind);
            assert!(valid_core(&data));
            assert!(!valid_core(&data[..data.len() - 1]));
            let mut trailing = data.clone();
            trailing.push(0);
            assert!(!valid_core(&trailing));
            for (offset, bad) in [(0, 0), (4, 2), (5, 10)] {
                let mut invalid = data.clone();
                invalid[offset] = bad;
                assert!(!valid_core(&invalid));
            }
        }
        assert!(valid_core(&core(CORE_MAX, 6)));
        assert!(!valid_core(&core(CORE_MAX + 1, 6)));
        assert!(!valid_core(&core(CORE_MAX - CORE_TAG + 1, 1)));
    }

    #[test]
    fn reordered_fragments_deliver_once_and_duplicates_do_not_renew_lease() {
        let now = Instant::now();
        let mut stats = Counters::default();
        let mut r = Reassembly::new(now, 64);
        let data = core(CORE_MAX, 6);
        let frame = Encoded::new(1, &data);
        let second = frame.second.unwrap();
        assert!(r.ingest(second.clone(), now, &mut stats).is_none());
        assert!(r.ingest(second.clone(), now + Duration::from_millis(100), &mut stats).is_none());
        assert_eq!(r.deadline(), Some(now + FRESHNESS));
        assert_eq!(r.ingest(frame.first.clone(), now + Duration::from_millis(150), &mut stats).unwrap().as_ref(), data.as_slice());
        assert!(r.ingest(frame.first, now + Duration::from_millis(180), &mut stats).is_none());
        assert!(r.ingest(second, now + Duration::from_millis(190), &mut stats).is_none());
        assert_eq!(stats.rx_datagrams, 1);
        assert_eq!(stats.rx_fragments, 5);
        assert_eq!(stats.drop_fragment_duplicate, 3);
        assert_eq!(stats.drop_invalid, 3);
    }

    #[test]
    fn late_half_survives_a_gateway_burst_refill_and_queue_gaps_once() {
        let now = Instant::now();
        let mut stats = Counters::default();
        let mut r = Reassembly::new(now, GATEWAY_BURST);
        let large = core(CORE_MAX, 6);
        let small = core(100, 6);
        let pending = Encoded::new(1, &large);
        assert!(r.ingest(pending.first.clone(), now, &mut stats).is_none());
        let overtakers = (2 + MAX_QUEUED as u64)..;
        for seq in overtakers.clone().take(GATEWAY_BURST as usize - 1) {
            assert!(r.ingest(Encoded::new(seq, &small).first, now, &mut stats).is_some());
        }
        let late = now + FRESHNESS - Duration::from_millis(1);
        let refill = (RATE_PER_SECOND * 249 / 1000) as usize;
        for seq in overtakers.skip(GATEWAY_BURST as usize - 1).take(refill) {
            assert!(r.ingest(Encoded::new(seq, &small).first, late, &mut stats).is_some());
        }
        let second = pending.second.unwrap();
        assert_eq!(r.ingest(second.clone(), late, &mut stats).unwrap().as_ref(), large.as_slice());
        assert!(r.ingest(pending.first, late, &mut stats).is_none());
        assert!(r.ingest(second, late, &mut stats).is_none());
        assert_eq!(stats.rx_datagrams, GATEWAY_BURST + refill as u64);
        assert_eq!(stats.drop_fragment_duplicate, 2);
    }

    #[test]
    fn conflicting_or_noncanonical_fragments_never_join() {
        let now = Instant::now();
        let mut stats = Counters::default();
        let mut r = Reassembly::new(now, 64);
        let frame = Encoded::new(1, &core(1100, 6));
        let other = Encoded::new(1, &core(1200, 6));
        let invalid = frame.first.slice(..frame.first.len() - 1);
        assert!(r.ingest(invalid, now, &mut stats).is_none());
        assert!(r.ingest(frame.first, now, &mut stats).is_none());
        assert!(r.ingest(other.second.unwrap(), now, &mut stats).is_none());
        assert!(r.ingest(frame.second.unwrap(), now, &mut stats).is_none());
        assert_eq!(r.len(), 0);
        assert_eq!(stats.drop_fragment_invalid, 2);
        assert_eq!(stats.drop_fragment_duplicate, 1);
    }

    #[test]
    fn incomplete_overflow_and_expiry_retire_old_sequences() {
        let now = Instant::now();
        let mut stats = Counters::default();
        let mut r = Reassembly::new(now, 64);
        let data = core(1050, 6);
        for seq in 1..=17 {
            assert!(r.ingest(Encoded::new(seq, &data).first, now, &mut stats).is_none());
        }
        assert_eq!(r.len(), INCOMPLETE_MAX);
        assert!(r.ingest(Encoded::new(1, &data).second.unwrap(), now, &mut stats).is_none());
        assert!(r.ingest(Encoded::new(2, &data).second.unwrap(), now + FRESHNESS, &mut stats).is_none());
        assert_eq!(r.len(), 0);
        assert_eq!(stats.drop_full, 1);
        assert_eq!(stats.drop_fragment_full, 1);
        assert_eq!(stats.drop_expired, 16);
        assert_eq!(stats.drop_fragment_expired, 16);
        assert_eq!(stats.drop_fragment_duplicate, 2);

        let data = core(100, 1);
        assert!(r.ingest(Encoded::new(17 + REPLAY_WINDOW, &data).first, now + FRESHNESS, &mut stats).is_some());
        assert!(r.ingest(Encoded::new(17, &data).first, now + FRESHNESS, &mut stats).is_none());
        assert_eq!(stats.drop_fragment_stale, 1);
    }

    #[test]
    fn rate_admits_burst_then_refills_exactly() {
        let now = Instant::now();
        let mut rate = Rate::new(now, 64);
        for _ in 0..64 {
            assert!(rate.accept(now));
        }
        assert!(!rate.accept(now));
        assert!(!rate.accept(now + Duration::from_millis(1)));
        assert!(!rate.accept(now + Duration::from_millis(2)));
        assert!(rate.accept(now + Duration::from_nanos(3_906_250)));
        assert!(!rate.accept(now + Duration::from_nanos(3_906_250)));
    }

    #[test]
    fn authenticated_player_and_relay_bursts_keep_the_same_refill() {
        let now = Instant::now();
        let mut relay = Rate::new(now, GATEWAY_BURST);
        let mut player = Rate::new(now, PLAYER_BURST);
        for _ in 0..PLAYER_BURST {
            assert!(relay.accept(now));
            assert!(player.accept(now));
        }
        assert!(!player.accept(now));
        for _ in PLAYER_BURST..GATEWAY_BURST {
            assert!(relay.accept(now));
        }
        assert!(!relay.accept(now));
        let next = now + Duration::from_nanos(3_906_250);
        assert!(player.accept(next));
        assert!(!player.accept(next));
        assert!(relay.accept(next));
        assert!(!relay.accept(next));
    }
}
