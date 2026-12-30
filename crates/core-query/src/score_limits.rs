use core_index::document::policy::WeightInterval;

/// How fast repeating a word stops paying.
const SATURATION_K: f64 = 0.9;
/// How much a long field counts against a match.
const NAME_LENGTH_B: f64 = 0.5;
const TEXT_LENGTH_B: f64 = 0.4;
/// The part of the quality the words make up.
pub(crate) const NAME_WORD_PART: f32 = 0.7;
pub(crate) const TEXT_WORD_PART: f32 = 0.8;

/// The limits a field's score stays between.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScoreBand {
    pub min: f32,
    pub max: f32,
}

impl From<WeightInterval> for ScoreBand {
    fn from(weight: WeightInterval) -> Self {
        Self { min: f32::from(weight.min), max: f32::from(weight.max) }
    }
}

/// How well `tf` occurrences in a field of `len` words match, 0..1.
pub(crate) fn saturation(tf: u32, len: Option<u32>, avg_len: f64, name_field: bool) -> f64 {
    if tf == 0 || avg_len <= 0.0 {
        return 0.0;
    }
    let b = if name_field { NAME_LENGTH_B } else { TEXT_LENGTH_B };
    let len = len.map_or(avg_len, f64::from);
    let x = f64::from(tf) / b.mul_add(len / avg_len, 1.0 - b);
    x / (x + SATURATION_K)
}

/// One query word in one field.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClauseMatch {
    pub clause: usize,
    /// How much of the word is there, 0..=1 (less for a typo or partial form).
    pub found: f32,
    /// `found` times the saturation.
    pub quality: f32,
    pub corrected: bool,
}

/// What one field of a document holds of the query.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldMatch {
    pub band: ScoreBand,
    /// A field with `$exact`, such as a title.
    pub name_field: bool,
    /// The whole value is the query.
    pub whole_value: bool,
    /// Name share (names) or word closeness (text), 0..=1.
    pub extra: f32,
    /// The value is a name once typos are corrected.
    pub corrected_name: bool,
    pub clauses: Vec<ClauseMatch>,
}

impl FieldMatch {
    pub(crate) const fn new(band: ScoreBand, name_field: bool) -> Self {
        Self {
            band,
            name_field,
            whole_value: false,
            extra: 0.0,
            corrected_name: false,
            clauses: Vec::new(),
        }
    }

    const fn word_part(&self) -> f32 {
        if self.name_field { NAME_WORD_PART } else { TEXT_WORD_PART }
    }

    /// Keeps the best form of each word.
    pub(crate) fn add(&mut self, new: ClauseMatch) {
        if new.found <= 0.0 {
            return;
        }
        let range = (self.band.max - self.band.min) * self.word_part();
        let min = self.band.min;
        let worth = |m: &ClauseMatch| min.mul_add(m.found, range * m.quality);
        match self.clauses.iter_mut().find(|m| m.clause == new.clause) {
            Some(old) => {
                if worth(&new) > worth(old) {
                    *old = new;
                }
            }
            None => self.clauses.push(new),
        }
    }

    /// The field's score, `0..=max`. `weights`: the idf of every query word.
    #[must_use]
    pub fn score(&self, weights: &[f32]) -> f32 {
        if self.whole_value {
            return self.band.max;
        }
        let total: f32 = weights.iter().sum();
        let mut found = 0.0f32;
        let mut words = 0.0f32;
        if total > 0.0 {
            for clause in &self.clauses {
                // a rare word has a bigger share of the query
                let share = weights.get(clause.clause).copied().unwrap_or(0.0) / total;
                found = share.mul_add(clause.found, found);
                words = share.mul_add(clause.quality, words);
            }
        }
        let extra = if self.corrected_name {
            self.extra.max(found.min(1.0))
        } else {
            self.extra
        };
        let part = self.word_part();
        let quality = part.mul_add(words, (1.0 - part) * extra);
        let score = self.band.min.mul_add(found, (self.band.max - self.band.min) * quality);
        if score.is_finite() {
            score.clamp(0.0, self.band.max)
        } else {
            0.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeating_pays_less_and_length_costs() {
        let sat = |tf| saturation(tf, Some(10), 10.0, true);
        assert!(sat(2) > sat(1) && sat(100) < 1.0);
        assert!(sat(2) - sat(1) > sat(3) - sat(2));
        assert!(saturation(1, Some(40), 10.0, false) < saturation(1, Some(5), 10.0, false));
    }
}