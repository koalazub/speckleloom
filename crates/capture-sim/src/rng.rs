use sha2::{Digest, Sha256};

use crate::kernel::ActorId;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SimSeed(u64);

impl SimSeed {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn value(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RngDomain {
    Scheduler,
    Camera,
    Piezo,
    Storage,
    Protocol,
    Transport,
    Supervisor,
    Replay,
    Preview,
    Service,
    Faults,
}

impl RngDomain {
    pub const ALL: &'static [RngDomain] = &[
        Self::Scheduler,
        Self::Camera,
        Self::Piezo,
        Self::Storage,
        Self::Protocol,
        Self::Transport,
        Self::Supervisor,
        Self::Replay,
        Self::Preview,
        Self::Service,
        Self::Faults,
    ];

    pub const fn code(self) -> u64 {
        match self {
            Self::Scheduler => 1,
            Self::Camera => 2,
            Self::Piezo => 3,
            Self::Storage => 4,
            Self::Protocol => 5,
            Self::Transport => 6,
            Self::Supervisor => 7,
            Self::Replay => 8,
            Self::Preview => 9,
            Self::Service => 10,
            Self::Faults => 11,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Scheduler => "scheduler",
            Self::Camera => "camera",
            Self::Piezo => "piezo",
            Self::Storage => "storage",
            Self::Protocol => "protocol",
            Self::Transport => "transport",
            Self::Supervisor => "supervisor",
            Self::Replay => "replay",
            Self::Preview => "preview",
            Self::Service => "service",
            Self::Faults => "faults",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RngStream {
    seed: SimSeed,
    domain: RngDomain,
    actor: ActorId,
    slot: u32,
}

impl RngStream {
    pub const fn new(seed: SimSeed, domain: RngDomain, actor: ActorId, slot: u32) -> Self {
        Self {
            seed,
            domain,
            actor,
            slot,
        }
    }

    pub const fn seed(self) -> SimSeed {
        self.seed
    }

    pub const fn domain(self) -> RngDomain {
        self.domain
    }

    pub const fn actor(self) -> ActorId {
        self.actor
    }

    pub const fn slot(self) -> u32 {
        self.slot
    }

    pub fn generator(self) -> DetRng {
        let mut hasher = Sha256::new();
        hasher.update(b"capture-sim/rng/v1");
        hasher.update(self.seed.value().to_le_bytes());
        hasher.update(self.domain.code().to_le_bytes());
        hasher.update(self.actor.raw().to_le_bytes());
        hasher.update(self.slot.to_le_bytes());
        let digest = hasher.finalize();
        let mut state_bytes = [0u8; 8];
        for (slot, byte) in state_bytes.iter_mut().zip(digest.iter()) {
            *slot = *byte;
        }
        DetRng {
            state: u64::from_le_bytes(state_bytes),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DetRng {
    state: u64,
}

impl DetRng {
    pub const fn from_state(state: u64) -> Self {
        Self { state }
    }

    pub const fn state(&self) -> u64 {
        self.state
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.state;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }

    pub fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    pub fn next_bool(&mut self) -> bool {
        self.next_u64() & 1 == 1
    }

    pub fn below(&mut self, upper: u64) -> u64 {
        if upper <= 1 {
            let _ = self.next_u64();
            return 0;
        }
        let threshold = upper.wrapping_neg() % upper;
        loop {
            let value = self.next_u64();
            if value >= threshold {
                return value % upper;
            }
        }
    }

    pub fn fill_bytes(&mut self, output: &mut [u8]) {
        let (chunks, remainder) = output.as_chunks_mut::<8>();
        for chunk in chunks {
            let value = self.next_u64().to_le_bytes();
            chunk.copy_from_slice(&value);
        }
        if !remainder.is_empty() {
            let value = self.next_u64().to_le_bytes();
            for (slot, byte) in remainder.iter_mut().zip(value.iter()) {
                *slot = *byte;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DetRng, RngDomain, RngStream, SimSeed};
    use crate::kernel::ActorId;

    #[test]
    fn splitmix64_output_matches_pinned_sequence() {
        let mut rng = DetRng::from_state(0);
        assert_eq!(rng.next_u64(), 0xE220_A839_7B1D_CDAF);
        assert_eq!(rng.next_u64(), 0x6E78_9E6A_A1B9_65F4);
        assert_eq!(rng.next_u64(), 0x06C4_5D18_8009_454F);
        assert_eq!(rng.next_u64(), 0xF88B_B8A8_724C_81EC);
        assert_eq!(rng.next_u64(), 0x1B39_896A_51A8_749B);
    }

    #[test]
    fn stream_isolation_makes_draws_independent() {
        let seed = SimSeed::new(42);
        let actor = ActorId::new(1);
        let stream = RngStream::new(seed, RngDomain::Protocol, actor, 0);
        let mut first = stream.generator();
        let mut second = stream.generator();
        assert_eq!(stream.seed(), seed);
        assert_eq!(stream.domain(), RngDomain::Protocol);
        assert_eq!(stream.actor(), actor);
        assert_eq!(stream.slot(), 0);

        let first_values: Vec<u64> = (0..4).map(|_| first.next_u64()).collect();
        let second_values: Vec<u64> = (0..4).map(|_| second.next_u64()).collect();
        assert_eq!(first_values, second_values);

        let mut polluted = stream.generator();
        let _ = polluted.next_u64();
        let _ = polluted.next_u64();
        let _ = polluted.next_u64();
        let polluted_next = polluted.next_u64();
        let mut clean = stream.generator();
        let clean_values: Vec<u64> = (0..4).map(|_| clean.next_u64()).collect();
        assert_eq!(polluted_next, clean_values[3]);
    }

    #[test]
    fn seed_domain_actor_and_slot_separate_streams() {
        let seed = SimSeed::new(7);
        let actor = ActorId::new(1);
        let baseline = RngStream::new(seed, RngDomain::Protocol, actor, 0)
            .generator()
            .next_u64();
        let candidates = [
            RngStream::new(SimSeed::new(8), RngDomain::Protocol, actor, 0)
                .generator()
                .next_u64(),
            RngStream::new(seed, RngDomain::Transport, actor, 0)
                .generator()
                .next_u64(),
            RngStream::new(seed, RngDomain::Protocol, ActorId::new(2), 0)
                .generator()
                .next_u64(),
            RngStream::new(seed, RngDomain::Protocol, actor, 1)
                .generator()
                .next_u64(),
        ];
        for candidate in candidates {
            assert_ne!(candidate, baseline);
        }
    }

    #[test]
    fn bounded_bytes_bool_and_fill_are_deterministic() {
        let mut first = DetRng::from_state(123);
        let mut second = DetRng::from_state(123);
        let first_bounds: Vec<u64> = (0..32).map(|_| first.below(17)).collect();
        let second_bounds: Vec<u64> = (0..32).map(|_| second.below(17)).collect();
        assert_eq!(first_bounds, second_bounds);
        for value in &first_bounds {
            assert!(*value < 17);
        }
        assert!(first_bounds.iter().any(|value| *value != 0));
        let first_bools: Vec<bool> = (0..8).map(|_| first.next_bool()).collect();
        let second_bools: Vec<bool> = (0..8).map(|_| second.next_bool()).collect();
        assert_eq!(first_bools, second_bools);
        assert_eq!(first.next_u32(), second.next_u32());
        let mut first_bytes = [0u8; 21];
        let mut second_bytes = [0u8; 21];
        first.fill_bytes(&mut first_bytes);
        second.fill_bytes(&mut second_bytes);
        assert_eq!(first_bytes, second_bytes);
        let mut zero = DetRng::from_state(5);
        assert_eq!(zero.below(0), 0);
        assert_eq!(zero.below(1), 0);
        let mut one = DetRng::from_state(5);
        assert!(one.below(u64::MAX) < u64::MAX);
    }
}
