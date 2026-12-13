use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoopDetectionMode {
    Off,
    BlockLimit,
    NGram,
    PhraseFrequency,
    /// N-gram and phrase checks. Block length is not limited.
    Combined,
    /// Combined plus the block length limit. Opt-in: long legitimate
    /// reasoning trips a pure length cap.
    CombinedWithBlockLimit,
}

impl LoopDetectionMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::BlockLimit => "Block limit only",
            Self::NGram => "N-gram",
            Self::PhraseFrequency => "Phrase frequency",
            Self::Combined => "Combined",
            Self::CombinedWithBlockLimit => "Combined + block limit",
        }
    }

    fn uses_block_limit(self) -> bool {
        matches!(self, Self::BlockLimit | Self::CombinedWithBlockLimit)
    }

    fn uses_patterns(self) -> bool {
        matches!(self, Self::Combined | Self::CombinedWithBlockLimit)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoopDetectorConfig {
    pub mode: LoopDetectionMode,
    pub block_limit: usize,
    pub ngram_window: usize,
    pub ngram_threshold: usize,
    pub phrase_threshold: usize,
}

impl Default for LoopDetectorConfig {
    fn default() -> Self {
        Self {
            mode: LoopDetectionMode::Combined,
            block_limit: 10000,
            ngram_window: 128, // 64 caused false positives on ~60-char error strings
            ngram_threshold: 4, // 3 was too sensitive for legitimate multi-error analysis
            phrase_threshold: 10,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Detection {
    pub reason: String,
    pub sample: Option<String>,
}

pub struct LoopDetector {
    pub config: LoopDetectorConfig,
}

/// Characters of recent text in which `phrase_threshold` self-correction
/// phrases mean a loop.
const PHRASE_WINDOW_CHARS: usize = 2_000;

fn tail_chars(text: &str, count: usize) -> &str {
    match text.char_indices().rev().nth(count.saturating_sub(1)) {
        Some((index, _)) => &text[index..],
        None => text,
    }
}

fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_space = false;
    for c in text.chars() {
        if !c.is_whitespace() {
            out.push(c);
        } else if !in_space {
            out.push(' ');
        }
        in_space = c.is_whitespace();
    }
    out
}

impl LoopDetector {
    pub fn new(config: LoopDetectorConfig) -> Self {
        Self { config }
    }

    /// Checks for loops in the given full block content.
    /// Returns Some(Detection) if a loop is detected.
    pub fn check(&self, content: &str) -> Option<Detection> {
        if self.config.mode == LoopDetectionMode::Off {
            return None;
        }

        // 1. Block Limit Check
        if self.config.mode.uses_block_limit() && content.len() > self.config.block_limit {
            return Some(Detection {
                reason: format!("Block length ({} chars) exceeded limit", content.len()),
                sample: None,
            });
        }

        // 2. Phrase Frequency Check
        if self.config.mode == LoopDetectionMode::PhraseFrequency
            || self.config.mode.uses_patterns()
        {
            let phrases = [
                "Actually,",
                "Wait,",
                "I'll just",
                "I will just",
                "Instead, I'll",
                "Trying again",
                "Wait I'll try",
            ];
            // Only recent text counts: long, healthy reasoning says "Wait," ten
            // times over 8-20K characters; a model going in circles says it
            // every sentence or two.
            let recent = tail_chars(content, PHRASE_WINDOW_CHARS);
            let mut total_phrases = 0;
            for p in phrases {
                total_phrases += recent.matches(p).count();
            }
            if total_phrases >= self.config.phrase_threshold {
                return Some(Detection {
                    reason: format!(
                        "Excessive self-correction detected ({} phrases)",
                        total_phrases
                    ),
                    sample: None,
                });
            }
        }

        // 3. N-Gram Repetition Check
        if self.config.mode == LoopDetectionMode::NGram || self.config.mode.uses_patterns() {
            // Indentation is not repetition: a window over nested code is
            // mostly spaces and matches any similar nesting.
            let content = &collapse_whitespace(content);
            let chars: Vec<char> = content.chars().collect();
            if chars.len() >= self.config.ngram_window * 2 {
                let window_size = self.config.ngram_window;
                let last_window_chars = &chars[chars.len() - window_size..];
                let last_window: String = last_window_chars.iter().collect();

                // Count how many times this specific window appears in the whole block
                let occurrences = content.matches(&last_window).count();
                if occurrences >= self.config.ngram_threshold {
                    let mut sample = last_window;
                    let sample_chars: Vec<char> = sample.chars().collect();
                    if sample_chars.len() > 80 {
                        sample = format!(
                            "...{}",
                            sample_chars[sample_chars.len() - 77..]
                                .iter()
                                .collect::<String>()
                        );
                    }
                    return Some(Detection {
                        reason: format!(
                            "Repeating pattern detected (sequence seen {} times)",
                            occurrences
                        ),
                        sample: Some(sample),
                    });
                }
            }
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_block_limit() {
        let config = LoopDetectorConfig {
            mode: LoopDetectionMode::BlockLimit,
            block_limit: 10,
            ..Default::default()
        };
        let detector = LoopDetector::new(config);
        assert!(detector.check("short").is_none());
        assert!(detector.check("this is a very long block").is_some());
    }

    #[test]
    fn default_combined_mode_does_not_cap_block_length() {
        let detector = LoopDetector::new(LoopDetectorConfig::default());
        assert_eq!(detector.config.mode, LoopDetectionMode::Combined);
        let long_unique: String = (0..3000).map(|i| format!("step {i}; ")).collect();
        assert!(long_unique.len() > detector.config.block_limit);
        assert!(detector.check(&long_unique).is_none());

        let capped = LoopDetector::new(LoopDetectorConfig {
            mode: LoopDetectionMode::CombinedWithBlockLimit,
            ..Default::default()
        });
        assert!(capped.check(&long_unique).is_some());
    }

    #[test]
    fn deeply_indented_code_is_not_a_loop() {
        let detector = LoopDetector::new(LoopDetectorConfig::default());
        let indent = " ".repeat(52);
        let mut code = String::new();
        for (index, line) in [
            "RichText::new(name)",
            ".size(16.0)",
            ".strong()",
            ".color(WHITE),",
            "RichText::new(day)",
            ".size(11.0)",
            ".strong()",
            ".color(GRAY),",
            "RichText::new(label)",
            ".size(14.0)",
            ".strong()",
            ".color(BLUE),",
            "RichText::new(total)",
            ".size(12.0)",
            ".strong()",
            ".color(RED),",
        ]
        .iter()
        .enumerate()
        {
            code.push_str(&format!("{indent}{line}\n"));
            assert!(detector.check(&code).is_none(), "line {index}");
        }
        let looping = format!(
            "{indent}Let me read the file again and then decide what to do next with it.\n"
        )
        .repeat(9);
        assert!(detector.check(&looping).is_some());
    }

    #[test]
    fn test_ngram_detection() {
        let config = LoopDetectorConfig {
            mode: LoopDetectionMode::NGram,
            ngram_window: 5,
            ngram_threshold: 3,
            ..Default::default()
        };
        let detector = LoopDetector::new(config);
        // "abcde" repeated 3 times
        let result = detector.check("abcde...abcde...abcde");
        assert!(result.is_some());
        assert_eq!(result.unwrap().sample.unwrap(), "abcde");
        assert!(detector.check("abcdefghijk").is_none());
    }

    #[test]
    fn test_phrase_frequency() {
        let config = LoopDetectorConfig {
            mode: LoopDetectionMode::PhraseFrequency,
            phrase_threshold: 3,
            ..Default::default()
        };
        let detector = LoopDetector::new(config);
        assert!(
            detector
                .check("Actually, I'll do this. Wait, Actually, no. Actually, yes.")
                .is_some()
        );
        assert!(detector.check("I will do this normally.").is_none());
    }

    /// Shaped like the qwen4 replies cut on 2026-12-12: ten corrections spread
    /// over ~8K characters of different text.
    #[test]
    fn corrections_spread_over_long_reasoning_are_not_a_loop() {
        let detector = LoopDetector::new(LoopDetectorConfig::default());
        let mut long = String::new();
        for step in 0..30 {
            long.push_str("Wait, ");
            for word in 0..130 {
                long.push_str(&format!("w{}é ", step * 1_000 + word));
            }
            assert!(detector.check(&long).is_none(), "cut at step {step}");
        }
        let circles: String = (0..10)
            .map(|n| format!("Wait, option {n} is better. "))
            .collect();
        assert!(detector.check(&format!("{long}{circles}")).is_some());
    }

    #[test]
    fn test_multibyte_characters_no_panic() {
        let config = LoopDetectorConfig {
            mode: LoopDetectionMode::Combined,
            ngram_window: 4,
            ngram_threshold: 2,
            ..Default::default()
        };
        let detector = LoopDetector::new(config);

        // This string contains multi-byte characters (─ is 3 bytes)
        // We repeat " ───" which is 4 characters.
        let content = "The directory structure is a mess. ─── ───";
        let result = detector.check(content);
        assert!(result.is_some());
        assert_eq!(result.unwrap().sample.unwrap(), " ───");
    }
}
