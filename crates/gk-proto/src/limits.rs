//! Monthly limits of money and tokens: the rows that `GET /me/budgets` answers and
//! `GET /me/budgets/events` sends.

use serde::{Deserialize, Serialize};

/// One limit of the caller and how much of it this month has used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonthlyLimit {
    /// Stable over months: `<block>:<user|group>:<id>:<kind>`, or
    /// `assignment:<provider_id>:<kind>` with the provider's id in the realm that is asked.
    pub id: String,
    pub source: Source,
    pub name: String,
    pub kind: LimitKind,
    /// Others use up the same limit.
    pub shared: bool,
    /// Micro-USD for [`LimitKind::Budget`], else tokens; so is `used`.
    pub limit: u64,
    pub used: u64,
    pub month: String,
    pub resets_at: i64,
    /// From this share of `limit` on the state is [`LimitState::Warning`].
    pub warn_percent: u8,
    pub state: LimitState,
}

/// Who sets a limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Policy,
    Assignment,
}

/// What a limit counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitKind {
    Budget,
    TokensIn,
    TokensOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitState {
    Ok,
    Warning,
    UsedUp,
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn the_json_names_of_a_row() {
        let rows = json!([
            {
                "id": "b1:user:7:budget", "source": "policy", "name": "Team", "kind": "budget",
                "shared": false, "limit": 5_000_000, "used": 0, "month": "2027-01",
                "resets_at": 1_801_440_000_000_i64, "warn_percent": 80, "state": "ok"
            },
            {
                "id": "assignment:3:tokens_in", "source": "assignment", "name": "OpenAI",
                "kind": "tokens_in", "shared": true, "limit": 100, "used": 90,
                "month": "2027-01", "resets_at": 1_801_440_000_000_i64, "warn_percent": 80,
                "state": "warning"
            },
            {
                "id": "assignment:3:tokens_out", "source": "assignment", "name": "OpenAI",
                "kind": "tokens_out", "shared": true, "limit": 100, "used": 100,
                "month": "2027-01", "resets_at": 1_801_440_000_000_i64, "warn_percent": 80,
                "state": "used_up"
            }
        ]);
        let limits = Vec::<MonthlyLimit>::deserialize(&rows).expect("the rows of the server");
        let kinds: Vec<_> = limits
            .iter()
            .map(|limit| (limit.source, limit.kind, limit.state))
            .collect();
        assert_eq!(
            kinds,
            [
                (Source::Policy, LimitKind::Budget, LimitState::Ok),
                (Source::Assignment, LimitKind::TokensIn, LimitState::Warning),
                (Source::Assignment, LimitKind::TokensOut, LimitState::UsedUp),
            ]
        );
        let written: Value = serde_json::to_value(&limits).expect("serialises");
        assert_eq!(written, rows);
    }
}
