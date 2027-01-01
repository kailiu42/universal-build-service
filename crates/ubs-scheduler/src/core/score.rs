//! Lexicographic ordering within the exact integer range of PostgreSQL float8.

const WAIT_BITS: u32 = 17;
const WAIT_MAX: u64 = (1 << WAIT_BITS) - 1;
// Keep the high fields in their existing persisted positions.
const RANK_SHIFT: u32 = 27;

/// 8 bits of signed priority, 16 inverse load, one source-change bit,
/// and seventeen seconds-of-waiting bits.
pub fn dispatch_score(priority: i8, load: u16, source_change: bool, wait: u64) -> f64 {
    let rank = u64::from(priority.cast_unsigned() ^ 0x80);
    let rank = (rank << 16) | u64::from(!load);
    let rank = (rank << 1) | u64::from(source_change);
    ((rank << RANK_SHIFT) | wait.min(WAIT_MAX)) as f64
}

#[cfg(kani)]
mod verification;
