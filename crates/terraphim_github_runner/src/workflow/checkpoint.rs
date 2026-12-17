//! A one-use retry decision scoped to a validated workflow invocation. The caller
//! supplies the binding and a trusted completed outcome; transport errors are not outcomes.

pub(super) struct SingleRetry<'a> {
    step: (usize, &'a str),
    failure: (u8, &'a str),
    checkpoint: String,
    used: bool,
}

impl<'a> SingleRetry<'a> {
    pub(super) fn new(step: (usize, &'a str), failure: (u8, &'a str), checkpoint: String) -> Self {
        Self {
            step,
            failure,
            checkpoint,
            used: false,
        }
    }

    pub(super) fn binds(&self, id: &str) -> bool {
        !id.is_empty() && id == self.checkpoint
    }

    /// Consume the budget before starting restore, even if restore subsequently fails.
    pub(super) fn claim(&mut self, step: (usize, &str), outcome: (i32, &str), id: &str) -> bool {
        if self.used
            || step != self.step
            || self.failure.0 == 0
            || self.failure.1.is_empty()
            || outcome != (i32::from(self.failure.0), self.failure.1)
            || !self.binds(id)
        {
            return false;
        }
        self.used = true;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::SingleRetry;

    #[test]
    fn only_the_named_step_exact_failure_and_bound_snapshot_can_claim_once() {
        let step = (3, "check");
        let outcome = (17, "verified failure");
        let id = "lease-1:seed";
        let mut policy = SingleRetry::new(step, (17, "verified failure"), id.into());
        for (candidate, observed, snapshot) in [
            ((2, "check"), outcome, id),
            ((3, "other"), outcome, id),
            (step, (18, "verified failure"), id),
            (step, (17, "verified failure\n"), id),
            (step, outcome, "lease-2:seed"),
            (step, outcome, ""),
        ] {
            assert!(!policy.claim(candidate, observed, snapshot));
        }
        assert!(policy.claim(step, outcome, id));
        assert!(!policy.claim(step, outcome, id));
    }

    #[test]
    fn success_or_missing_evidence_never_authorizes_replay() {
        for (code, evidence, id) in [
            (0, "completed", "bound"),
            (1, "", "bound"),
            (1, "failure", ""),
        ] {
            let mut policy = SingleRetry::new((0, "check"), (code, evidence), id.into());
            assert!(!policy.claim((0, "check"), (i32::from(code), evidence), id));
        }
    }
}
