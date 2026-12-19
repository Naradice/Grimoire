use rusqlite::Transaction;

/// A stable 128-bit identifier made of its parts.
///
/// Used where the same inputs must give the same id after a crash (an action
/// is `hash(trigger event, ordinal, kind, target)`), so a replayed decision
/// meets its own row instead of making a second one. FNV-1a is enough: the
/// parts are ours, not an attacker's, and the output is only ever compared for
/// equality. `std`'s hasher is not stable across releases, so it is not used.
pub(crate) fn stable_id(prefix: &str, parts: &[&str]) -> String {
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut lanes = [0xcbf2_9ce4_8422_2325_u64, 0x8422_2325_cbf2_9ce4_u64];
    for part in parts {
        for byte in part.bytes().chain(std::iter::once(0x1f)) {
            for lane in &mut lanes {
                *lane ^= u64::from(byte);
                *lane = lane.wrapping_mul(PRIME);
            }
        }
    }
    format!("{prefix}-{:016x}{:016x}", lanes[0], lanes[1])
}

/// A random identifier, made the way Core makes its other ids.
pub(crate) fn random_id(tx: &Transaction<'_>, prefix: &str) -> rusqlite::Result<String> {
    tx.query_row("SELECT ?1 || '-' || lower(hex(randomblob(16)))", [prefix], |row| row.get(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_parts_give_the_same_id_and_other_parts_do_not() {
        assert_eq!(stable_id("act", &["a", "b"]), stable_id("act", &["a", "b"]));
        assert_ne!(stable_id("act", &["a", "b"]), stable_id("act", &["b", "a"]));
        // The separator keeps ("ab", "c") apart from ("a", "bc").
        assert_ne!(stable_id("act", &["ab", "c"]), stable_id("act", &["a", "bc"]));
    }
}
