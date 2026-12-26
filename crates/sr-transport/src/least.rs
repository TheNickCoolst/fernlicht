//! The smallest value of the last while.

/// Remembers the smallest value of about the last ten seconds, or whatever the
/// span is, without keeping them all.
#[derive(Debug, Clone, Copy)]
pub struct Least {
    span_us: u64,
    since_us: u64,
    /// Of the span before this one.
    before: Option<i64>,
    now: Option<i64>,
}

impl Least {
    /// Forget values after one to two times `span_us`.
    pub fn new(span_us: u64) -> Self {
        Least {
            span_us,
            since_us: 0,
            before: None,
            now: None,
        }
    }

    /// Take in a value.
    pub fn add(&mut self, at_us: u64, value: i64) {
        if at_us.saturating_sub(self.since_us) >= self.span_us {
            self.since_us = at_us;
            self.before = self.now.take();
        }
        self.now = Some(self.now.map_or(value, |v| v.min(value)));
    }

    /// The smallest one, if there is any.
    pub fn get(&self) -> Option<i64> {
        match (self.before, self.now) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Start again from `value`: the old ones have become meaningless.
    pub fn restart(&mut self, at_us: u64, value: i64) {
        *self = Least {
            since_us: at_us,
            now: Some(value),
            ..Least::new(self.span_us)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_values_are_forgotten() {
        let mut least = Least::new(10);
        assert_eq!(least.get(), None);
        least.add(0, 5);
        least.add(3, -2);
        least.add(9, 7);
        assert_eq!(least.get(), Some(-2));
        least.add(12, 8);
        assert_eq!(least.get(), Some(-2), "still in the span before");
        least.add(25, 9);
        assert_eq!(least.get(), Some(8));
        least.restart(26, 20);
        assert_eq!(least.get(), Some(20));
    }
}
