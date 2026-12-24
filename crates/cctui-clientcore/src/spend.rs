//! What the sessions of a window have cost. Times are unix milliseconds: the
//! caller supplies the clock.

/// One session's contribution to spend, pulled out of the list row.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionSpend {
    /// `None` when the harness never reported one; grouped as `unknown`.
    pub model: Option<String>,
    /// `None` for a session the server has no registration time for: it can be
    /// counted in the lifetime total but in no window.
    pub registered_at_ms: Option<i64>,
    pub cost_usd: f64,
    pub tokens: u64,
}

/// Lifetime cost of the sessions registered at or after `cutoff_ms`.
///
/// This is what the session list can answer: not spend incurred inside the
/// window, but what the window's sessions have cost in total.
#[must_use]
pub fn spend_since(sessions: &[SessionSpend], cutoff_ms: i64) -> f64 {
    let total: f64 = sessions
        .iter()
        .filter(|s| s.registered_at_ms.is_some_and(|at| at >= cutoff_ms))
        .map(|s| s.cost_usd)
        .sum();
    // `Sum for f64` folds from -0.0, which formats as "-0.00".
    total + 0.0
}

#[cfg(test)]
mod tests {
    use super::{SessionSpend, spend_since};

    fn session(model: Option<&str>, at: Option<i64>, cost: f64) -> SessionSpend {
        SessionSpend {
            model: model.map(ToOwned::to_owned),
            registered_at_ms: at,
            cost_usd: cost,
            tokens: 0,
        }
    }

    #[test]
    fn spend_since_ignores_undated_and_older_sessions() {
        let rows =
            [session(None, Some(100), 1.0), session(None, Some(99), 2.0), session(None, None, 4.0)];
        assert!((spend_since(&rows, 100) - 1.0).abs() < 1e-9);
        assert!(spend_since(&[], 0).abs() < 1e-9);
    }
}
