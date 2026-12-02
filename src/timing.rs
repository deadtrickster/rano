//! Timing assertions, on a machine that is not ours alone.
//!
//! The gate runs several suites at once, so a single sample of anything can be many times its
//! honest cost, and a test that asserts SPEED goes red naming the code when the answer was the
//! machine. What makes that fixable rather than merely inconvenient: contention only ever makes a
//! sample SLOWER, never faster. So the smallest of a few samples is the one closest to what the
//! code costs, and that is the sample the assertion judges.
//!
//! A test that asserts a deadline FIRED is the other shape and stays tight — there the slow answer
//! is the one under test, and a generous bound would stop testing anything. And a test that can
//! assert a COUNT — bytes read, rows returned, work done — needs no clock at all.

/// The least contended of `tries` samples of a comparison between two costs: the pair whose ratio
/// is smallest, in thousandths.
///
/// `f` runs to completion each time, so it has to be safe to repeat. A stall that lands on one side
/// of a ratio moves the ratio even though neither number is the code's, which is how a speed-up
/// test goes red on a loaded machine; two sides that inflate together cannot answer it, and that is
/// the whole point of judging a ratio rather than an absolute.
pub(crate) fn best_ratio(tries: usize, mut f: impl FnMut() -> (u128, u128)) -> (u128, u128) {
    let mut best: Option<((u128, u128), u128)> = None;
    for _ in 0..tries.max(1) {
        let (numerator, denominator) = f();
        let ratio = numerator.saturating_mul(1000) / denominator.max(1);
        if best.as_ref().is_none_or(|(_, r)| ratio < *r) {
            best = Some(((numerator, denominator), ratio));
        }
    }
    best.expect("tries.max(1) runs at least once").0
}

/// How many runnable tasks share each core right now. Zero where the platform says nothing.
fn run_queue() -> f64 {
    let mut v = [0f64; 1];
    // SAFETY: one `c_double` written only when the call returns 1, which is what it returns when
    // it filled one element. `getloadavg` exists on every unix rano builds on. `max` drops a NaN
    // rather than passing it on, because `clamp` would hand one straight through to the `as u32`.
    if unsafe { libc::getloadavg(v.as_mut_ptr(), 1) } == 1 {
        v[0].max(0.0)
    } else {
        0.0
    }
}

/// A wait for a worker to get somewhere, widened by the machine's run queue.
///
/// A fixed five seconds is a bet that the box is idle. Under a 32-way `cargo test` the loader
/// thread is starved rather than slow, and the test goes red naming the code when the answer was
/// the scheduler — the same mistake [`best_ratio`] answers for a speed assertion, in the shape of
/// a poll loop. So the budget is `base` times the passes through the run queue per core: one pass
/// per base second, floored at `base` so an idle box keeps the tight bound, and capped at 24 so a
/// real hang still fails in two minutes rather than wedging the suite.
///
/// Only for a wait whose predicate is "the worker arrived". A test that asserts a deadline FIRED
/// must keep a literal [`std::time::Duration`], or the widening removes what it was checking.
pub(crate) fn wait_budget(base: std::time::Duration) -> std::time::Duration {
    let cores = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .max(1);
    let passes = (run_queue() / cores as f64).clamp(1.0, 24.0) as u32;
    base.saturating_mul(passes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The floor is the base: an idle box gets exactly the bound the test asked for, so widening
    /// never quietly loosens a gate that was passing. And the cap holds, so a hang still ends.
    #[test]
    fn a_wait_budget_is_the_base_on_an_idle_box_and_bounded_on_a_saturated_one() {
        let base = std::time::Duration::from_secs(5);
        let got = wait_budget(base);
        assert!(got >= base, "a budget shrank below its base: {got:?}");
        assert!(got <= base * 24, "a budget grew without bound: {got:?}");
    }
}
