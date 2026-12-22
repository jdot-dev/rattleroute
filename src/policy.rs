//! A reservation is consumed before sending. No outcome refunds an attempt.

pub fn reserve(
    remaining: u32,
    tokens: u32,
    exact_route: bool,
    zero_price: bool,
    halted: bool,
) -> (bool, u32) {
    if halted || !exact_route || !zero_price || tokens == 0 || tokens > 4096 || remaining == 0 {
        (false, remaining)
    } else {
        (true, remaining - 1)
    }
}

/// Replay one journal byte. D consumes an attempt, Z records a verified zero.
/// Missing, duplicated and out-of-order events never grant a new attempt.
pub fn step(remaining: u32, pending: bool, event: u8) -> (bool, u32, bool) {
    if event == b'D' && !pending && remaining > 0 {
        (true, remaining - 1, true)
    } else if event == b'Z' && pending {
        (true, remaining, false)
    } else {
        (false, remaining, pending)
    }
}

/// Replay the entire journal. A missing receipt is a valid, closed state.
/// Once padding starts there can be no further events.
pub fn replay(limit: u32, events: &[u8]) -> (bool, u32, bool) {
    let mut remaining = limit;
    let mut pending = false;
    let mut padding = false;
    for &event in events {
        if event == b'.' {
            padding = true;
        } else {
            if padding {
                return (false, remaining, pending);
            }
            let (valid, left, next) = step(remaining, pending, event);
            if !valid {
                return (false, remaining, pending);
            }
            remaining = left;
            pending = next;
        }
    }
    (true, remaining, pending)
}

/// Only the decimal spellings 0 and 0.0... qualify. Never round a tiny fee.
pub fn explicit_zero(text: &[u8]) -> bool {
    match text {
        [b'0'] => true,
        [b'0', b'.', b'0', tail @ ..] => {
            for &digit in tail {
                if digit != b'0' {
                    return false;
                }
            }
            true
        }
        _ => false,
    }
}

/// A null upstream subtotal needs both of its validated zero components.
pub fn itemized(null_subtotal: bool, prompt_zero: bool, completion_zero: bool) -> bool {
    !null_subtotal || (prompt_zero && completion_zero)
}

/// Use subtraction after comparison, so even malformed u64 totals cannot wrap.
pub fn balanced(
    prompt: u64,
    completion: u64,
    total: u64,
    limit: u32,
    cached: u64,
    reasoning: u64,
) -> bool {
    prompt > 0
        && completion > 0
        && completion <= limit as u64
        && prompt <= total
        && total - prompt == completion
        && cached <= prompt
        && reasoning <= completion
}

/// Apply the same literal test as the catalog and every optional charge.
pub fn release(cost: &[u8], exact: bool, byok: bool, complete: bool, usage_ok: bool) -> bool {
    exact && !byok && complete && usage_ok && explicit_zero(cost)
}

/// Partition a pool once. No lane can borrow a neighbor's unused budget.
pub fn allocate(unassigned: u32, requested: u32) -> (bool, u32) {
    if requested == 0 || requested > 256 || requested > unassigned {
        (false, unassigned)
    } else {
        (true, unassigned - requested)
    }
}

/// A planning hint alone cannot spend. Every POST still calls reserve.
pub fn horizon(remaining: u32, available: u32) -> u32 {
    let n = if remaining < available {
        remaining
    } else {
        available
    };
    if n > 4 {
        4
    } else {
        n
    }
}

/// A restarted process or intervening debit invalidates the advertised ordinal.
pub fn current(expected: u32, ordinal: u32, same_epoch: bool) -> bool {
    same_epoch && ordinal > 0 && ordinal == expected
}

/// Check a credential lease both before planning and before committing a dispatch.
pub fn active(now: u64, expires: u64, unchanged: bool) -> bool {
    unchanged && now < expires
}

/// The optional second implementation must return the identical decision and balance.
pub fn authorize(
    remaining: u32,
    tokens: u32,
    exact: bool,
    priced: bool,
    halted: bool,
    fresh: bool,
    leased: bool,
) -> (bool, u32) {
    reserve(
        remaining,
        tokens,
        exact,
        priced,
        halted || !fresh || !leased,
    )
}
