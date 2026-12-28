use serde::{Deserialize, Serialize};

pub(crate) const QUIZ_QUESTION_COUNT: usize = 8;
pub(crate) const QUIZ_PASS_THRESHOLD: usize = 6;
pub(crate) const VERIFICATION_TIMEOUT_MS: u64 = 80_000;

/// Compute required correct count for a quiz of `total` questions.
/// For 8 questions this is 6 (75%). If the question bank has fewer than 8
/// questions, scale proportionally with ceiling rounding so at least 75%
/// accuracy is required without ever exceeding `total`.
pub(crate) fn pass_threshold_for(total: usize) -> usize {
    if total == 0 {
        return 0;
    }
    if total >= QUIZ_QUESTION_COUNT {
        return QUIZ_PASS_THRESHOLD;
    }
    (total * QUIZ_PASS_THRESHOLD).div_ceil(QUIZ_QUESTION_COUNT)
}

pub(crate) fn is_expired(deadline_ms: Option<u64>, now_ms: u64) -> bool {
    deadline_ms.is_some_and(|deadline| now_ms >= deadline)
}

pub(crate) fn remaining_seconds(deadline_ms: Option<u64>, now_ms: u64) -> u64 {
    match deadline_ms {
        Some(deadline) => deadline.saturating_sub(now_ms).div_ceil(1000),
        None => VERIFICATION_TIMEOUT_MS / 1000,
    }
}

struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

/// Draw `bank_len.min(count)` unique question indices from `0..bank_len`
/// using a Fisher-Yates partial shuffle seeded by `seed`.
pub(crate) fn draw_unique_questions(bank_len: usize, count: usize, seed: u64) -> Vec<usize> {
    let take = bank_len.min(count);
    if take == 0 {
        return Vec::new();
    }
    let mut pool: Vec<usize> = (0..bank_len).collect();
    let mut rng = SplitMix64::new(seed);
    for i in 0..take {
        let remaining = bank_len - i;
        let offset = (rng.next_u64() as usize) % remaining;
        pool.swap(i, i + offset);
    }
    pool.truncate(take);
    pool
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct QuizSession {
    pub question_indices: Vec<usize>,
    pub pass_threshold: usize,
    pub current_step: usize,
    pub correct_count: usize,
    #[serde(default)]
    pub quiz_msg_id: Option<u32>,
    #[serde(default)]
    pub final_opt_idx: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum QuizStepEffect {
    TimedOut,
    Stale {
        current_step: usize,
        total: usize,
        current_quiz_msg_id: Option<u32>,
    },
    Advance {
        next_step: usize,
        total: usize,
        pass_threshold: usize,
        next_q_idx: usize,
        correct_count: usize,
        answered_correct: bool,
    },
    ReadyToSettle {
        new_correct_count: usize,
        total: usize,
        pass_threshold: usize,
        passed: bool,
        opt_idx: usize,
    },
}

impl QuizSession {
    pub(crate) fn new(bank_len: usize, seed: u64) -> Option<Self> {
        let question_indices = draw_unique_questions(bank_len, QUIZ_QUESTION_COUNT, seed);
        if question_indices.is_empty() {
            return None;
        }
        let pass_threshold = pass_threshold_for(question_indices.len());
        Some(Self {
            question_indices,
            pass_threshold,
            current_step: 0,
            correct_count: 0,
            quiz_msg_id: None,
            final_opt_idx: None,
        })
    }

    pub(crate) fn total(&self) -> usize {
        self.question_indices.len()
    }

    pub(crate) fn current_question_index(&self) -> Option<usize> {
        self.question_indices.get(self.current_step).copied()
    }

    pub(crate) fn evaluate_answer(
        &self,
        expected_attempt: u32,
        submitted_attempt: u32,
        step: usize,
        q_idx: usize,
        opt_idx: usize,
        correct: bool,
        deadline_ms: Option<u64>,
        now_ms: u64,
    ) -> QuizStepEffect {
        let total = self.question_indices.len();
        if submitted_attempt != expected_attempt {
            return QuizStepEffect::Stale {
                current_step: self.current_step,
                total,
                current_quiz_msg_id: self.quiz_msg_id,
            };
        }
        if is_expired(deadline_ms, now_ms) {
            return QuizStepEffect::TimedOut;
        }
        if self.current_step >= total
            || step != self.current_step
            || self.question_indices.get(step) != Some(&q_idx)
        {
            return QuizStepEffect::Stale {
                current_step: self.current_step,
                total,
                current_quiz_msg_id: self.quiz_msg_id,
            };
        }

        let new_correct_count = self.correct_count + usize::from(correct);
        if step + 1 < total {
            QuizStepEffect::Advance {
                next_step: step + 1,
                total,
                pass_threshold: self.pass_threshold,
                next_q_idx: self.question_indices[step + 1],
                correct_count: new_correct_count,
                answered_correct: correct,
            }
        } else {
            QuizStepEffect::ReadyToSettle {
                new_correct_count,
                total,
                pass_threshold: self.pass_threshold,
                passed: new_correct_count >= self.pass_threshold,
                opt_idx,
            }
        }
    }

    pub(crate) fn apply_advance(&mut self, next_step: usize, new_correct_count: usize) {
        self.current_step = next_step;
        self.correct_count = new_correct_count;
    }

    pub(crate) fn apply_final(&mut self, new_correct_count: usize, opt_idx: usize) {
        self.current_step = self.question_indices.len();
        self.correct_count = new_correct_count;
        self.final_opt_idx = Some(opt_idx);
    }

    pub(crate) fn is_retry_of_final(&self, step: usize, q_idx: usize, opt_idx: usize) -> bool {
        let total = self.question_indices.len();
        total > 0
            && self.current_step == total
            && step + 1 == total
            && self.question_indices.get(step) == Some(&q_idx)
            && self.final_opt_idx == Some(opt_idx)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ParsedAnswerCallback {
    Quiz {
        group_id: i64,
        attempt: u32,
        step: usize,
        q_idx: usize,
        opt_idx: usize,
    },
    Legacy {
        group_id: i64,
        q_idx: usize,
        opt_idx: usize,
    },
}

pub(crate) fn format_answer_callback(
    group_id: i64,
    attempt: u32,
    step: usize,
    q_idx: usize,
    opt_idx: usize,
) -> String {
    format!("answer:{group_id}:{attempt}:{step}:{q_idx}:{opt_idx}")
}

pub(crate) fn parse_answer_callback(data: &str) -> Option<ParsedAnswerCallback> {
    let parts: Vec<&str> = data.split(':').collect();
    if parts.first().copied() != Some("answer") {
        return None;
    }
    match parts.len() {
        6 => Some(ParsedAnswerCallback::Quiz {
            group_id: parts[1].parse().ok()?,
            attempt: parts[2].parse().ok()?,
            step: parts[3].parse().ok()?,
            q_idx: parts[4].parse().ok()?,
            opt_idx: parts[5].parse().ok()?,
        }),
        4 => Some(ParsedAnswerCallback::Legacy {
            group_id: parts[1].parse().ok()?,
            q_idx: parts[2].parse().ok()?,
            opt_idx: parts[3].parse().ok()?,
        }),
        _ => None,
    }
}

pub(crate) fn format_question_text(
    step: usize,
    total: usize,
    pass_threshold: usize,
    remaining_secs: u64,
    question_text: &str,
) -> String {
    let timeout_secs = VERIFICATION_TIMEOUT_MS / 1000;
    format!(
        "📝 入群验证｜第 {}/{} 题\n⏱ 总限时 {} 秒｜剩余约 {} 秒\n🎯 规则：连续答完 {} 题，答对 ≥ {} 题通过\n\n{}\n\nPlease answer ({}/{}):",
        step + 1,
        total,
        timeout_secs,
        remaining_secs,
        total,
        pass_threshold,
        question_text,
        step + 1,
        total,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn draw_8_unique_questions_from_18_question_bank() {
        let mut distinct_draws = HashSet::new();
        for seed in 0..100u64 {
            let picked = draw_unique_questions(18, QUIZ_QUESTION_COUNT, seed);
            assert_eq!(picked.len(), 8);
            let unique: HashSet<usize> = picked.iter().copied().collect();
            assert_eq!(unique.len(), 8, "seed {seed} produced duplicate questions");
            assert!(picked.iter().all(|&idx| idx < 18));
            distinct_draws.insert(picked);
        }
        assert!(
            distinct_draws.len() > 50,
            "expected varied random draws across seeds"
        );
    }

    #[test]
    fn small_question_bank_fallback_draws_unique_and_scales_threshold() {
        assert!(QuizSession::new(0, 42).is_none());
        assert_eq!(pass_threshold_for(0), 0);

        let expected_thresholds = [
            (1, 1),
            (2, 2),
            (3, 3),
            (4, 3),
            (5, 4),
            (6, 5),
            (7, 6),
            (8, 6),
            (18, 6),
        ];
        for (bank_len, expected_threshold) in expected_thresholds {
            let session = QuizSession::new(bank_len, 12345).expect("non-empty bank");
            let expected_len = bank_len.min(QUIZ_QUESTION_COUNT);
            assert_eq!(session.total(), expected_len);
            assert_eq!(session.pass_threshold, expected_threshold);
            let unique: HashSet<usize> = session.question_indices.iter().copied().collect();
            assert_eq!(unique.len(), expected_len);
            assert!(session.question_indices.iter().all(|&i| i < bank_len));
        }
    }

    fn run_full_8_question_quiz(answers: [bool; 8]) -> QuizStepEffect {
        let mut session = QuizSession::new(18, 999).expect("session");
        assert_eq!(session.total(), 8);
        assert_eq!(session.pass_threshold, 6);

        let deadline_ms = Some(100_000 + VERIFICATION_TIMEOUT_MS);
        let mut now_ms = 100_000;

        for (step, &is_correct) in answers.iter().enumerate() {
            now_ms += 5_000; // 8 * 5s = 40s < 80s
            let q_idx = session.question_indices[step];
            let effect = session.evaluate_answer(1, 1, step, q_idx, 0, is_correct, deadline_ms, now_ms);
            if step < 7 {
                // Must NEVER settle early before all 8 questions are answered.
                match effect {
                    QuizStepEffect::Advance {
                        next_step,
                        total,
                        pass_threshold,
                        next_q_idx,
                        correct_count,
                        answered_correct,
                    } => {
                        assert_eq!(next_step, step + 1);
                        assert_eq!(total, 8);
                        assert_eq!(pass_threshold, 6);
                        assert_eq!(next_q_idx, session.question_indices[step + 1]);
                        assert_eq!(answered_correct, is_correct);
                        session.apply_advance(next_step, correct_count);
                    }
                    other => panic!("expected Advance at step {step}, got {other:?}"),
                }
            } else {
                return effect;
            }
        }
        unreachable!()
    }

    #[test]
    fn pass_threshold_6_7_8_of_8_and_no_early_pass() {
        // 6/8 correct (even if first 6 are correct, must still answer Q7 and Q8)
        assert_eq!(
            run_full_8_question_quiz([true, true, true, true, true, true, false, false]),
            QuizStepEffect::ReadyToSettle {
                new_correct_count: 6,
                total: 8,
                pass_threshold: 6,
                passed: true,
                opt_idx: 0,
            }
        );
        // 7/8 correct
        assert_eq!(
            run_full_8_question_quiz([true, false, true, true, true, true, true, true]),
            QuizStepEffect::ReadyToSettle {
                new_correct_count: 7,
                total: 8,
                pass_threshold: 6,
                passed: true,
                opt_idx: 0,
            }
        );
        // 8/8 correct
        assert_eq!(
            run_full_8_question_quiz([true; 8]),
            QuizStepEffect::ReadyToSettle {
                new_correct_count: 8,
                total: 8,
                pass_threshold: 6,
                passed: true,
                opt_idx: 0,
            }
        );
    }

    #[test]
    fn fail_threshold_5_or_fewer_of_8_and_no_early_fail() {
        // 5/8 correct -> fail (must still complete all 8 questions even when 3 wrong early)
        assert_eq!(
            run_full_8_question_quiz([false, false, false, true, true, true, true, true]),
            QuizStepEffect::ReadyToSettle {
                new_correct_count: 5,
                total: 8,
                pass_threshold: 6,
                passed: false,
                opt_idx: 0,
            }
        );
        // 4/8 correct -> fail
        assert_eq!(
            run_full_8_question_quiz([true, false, true, false, true, false, true, false]),
            QuizStepEffect::ReadyToSettle {
                new_correct_count: 4,
                total: 8,
                pass_threshold: 6,
                passed: false,
                opt_idx: 0,
            }
        );
        // 0/8 correct -> fail
        assert_eq!(
            run_full_8_question_quiz([false; 8]),
            QuizStepEffect::ReadyToSettle {
                new_correct_count: 0,
                total: 8,
                pass_threshold: 6,
                passed: false,
                opt_idx: 0,
            }
        );
    }

    #[test]
    fn timeout_at_and_after_80_seconds_fails_immediately() {
        assert_eq!(VERIFICATION_TIMEOUT_MS, 80_000);
        let mut session = QuizSession::new(18, 7).expect("session");
        let start_ms = 1_000_000;
        let deadline_ms = Some(start_ms + VERIFICATION_TIMEOUT_MS);

        // Answer first 7 questions correctly within 79.999s
        for step in 0..7 {
            let q_idx = session.question_indices[step];
            let effect = session.evaluate_answer(
                1,
                1,
                step,
                q_idx,
                0,
                true,
                deadline_ms,
                start_ms + 79_999,
            );
            match effect {
                QuizStepEffect::Advance {
                    next_step,
                    correct_count,
                    ..
                } => session.apply_advance(next_step, correct_count),
                other => panic!("expected Advance before deadline, got {other:?}"),
            }
        }

        // Exact deadline boundary (80_000ms) -> TimedOut even with 7/7 correct so far
        let q7 = session.question_indices[7];
        assert_eq!(
            session.evaluate_answer(1, 1, 7, q7, 0, true, deadline_ms, start_ms + 80_000),
            QuizStepEffect::TimedOut
        );
        // Past deadline -> TimedOut
        assert_eq!(
            session.evaluate_answer(1, 1, 7, q7, 0, true, deadline_ms, start_ms + 85_000),
            QuizStepEffect::TimedOut
        );

        assert_eq!(remaining_seconds(deadline_ms, start_ms), 80);
        assert_eq!(remaining_seconds(deadline_ms, start_ms + 78_500), 2);
        assert_eq!(remaining_seconds(deadline_ms, start_ms + 79_999), 1);
        assert_eq!(remaining_seconds(deadline_ms, start_ms + 80_000), 0);
        assert_eq!(remaining_seconds(deadline_ms, start_ms + 90_000), 0);
        assert_eq!(remaining_seconds(None, start_ms), 80);
    }

    #[test]
    fn duplicate_and_out_of_order_submissions_are_idempotent() {
        let mut session = QuizSession::new(18, 55).expect("session");
        session.quiz_msg_id = Some(420);
        let deadline_ms = Some(100_000 + VERIFICATION_TIMEOUT_MS);
        let now_ms = 110_000;

        let q0 = session.question_indices[0];
        let q1 = session.question_indices[1];

        // First submission of step 0 succeeds and advances to step 1
        match session.evaluate_answer(1, 1, 0, q0, 2, true, deadline_ms, now_ms) {
            QuizStepEffect::Advance {
                next_step,
                correct_count,
                ..
            } => {
                assert_eq!(next_step, 1);
                assert_eq!(correct_count, 1);
                session.apply_advance(next_step, correct_count);
            }
            other => panic!("expected Advance, got {other:?}"),
        }

        // Duplicate submission of step 0 is ignored as Stale; score stays 1
        assert_eq!(
            session.evaluate_answer(1, 1, 0, q0, 2, true, deadline_ms, now_ms + 10),
            QuizStepEffect::Stale {
                current_step: 1,
                total: 8,
                current_quiz_msg_id: Some(420),
            }
        );
        assert_eq!(session.current_step, 1);
        assert_eq!(session.correct_count, 1);

        // Skipping ahead to step 2 is rejected as Stale
        let q2 = session.question_indices[2];
        assert_eq!(
            session.evaluate_answer(1, 1, 2, q2, 0, true, deadline_ms, now_ms + 20),
            QuizStepEffect::Stale {
                current_step: 1,
                total: 8,
                current_quiz_msg_id: Some(420),
            }
        );

        // Wrong question index for step 1 is rejected as Stale
        assert_eq!(
            session.evaluate_answer(1, 1, 1, q0, 0, true, deadline_ms, now_ms + 30),
            QuizStepEffect::Stale {
                current_step: 1,
                total: 8,
                current_quiz_msg_id: Some(420),
            }
        );

        // Wrong attempt ID is rejected as Stale even if step and q_idx match
        assert_eq!(
            session.evaluate_answer(2, 1, 1, q1, 0, true, deadline_ms, now_ms + 40),
            QuizStepEffect::Stale {
                current_step: 1,
                total: 8,
                current_quiz_msg_id: Some(420),
            }
        );

        // After committing final step, further submissions are Stale and only exact retry matches
        session.current_step = 7;
        session.correct_count = 6;
        let q7 = session.question_indices[7];
        session.apply_final(7, 3);
        assert_eq!(session.current_step, 8);
        assert_eq!(session.correct_count, 7);
        assert!(session.is_retry_of_final(7, q7, 3));
        assert!(!session.is_retry_of_final(7, q7, 1));
        assert!(!session.is_retry_of_final(6, session.question_indices[6], 3));
        assert_eq!(
            session.evaluate_answer(1, 1, 7, q7, 3, true, deadline_ms, now_ms + 50),
            QuizStepEffect::Stale {
                current_step: 8,
                total: 8,
                current_quiz_msg_id: Some(420),
            }
        );
    }

    #[test]
    fn callback_data_roundtrip_and_telegram_size_limit() {
        let encoded = format_answer_callback(-1001234567890, 42, 7, 17, 3);
        assert!(encoded.len() <= 64, "callback_data exceeded 64 bytes: {encoded}");
        assert_eq!(
            parse_answer_callback(&encoded),
            Some(ParsedAnswerCallback::Quiz {
                group_id: -1001234567890,
                attempt: 42,
                step: 7,
                q_idx: 17,
                opt_idx: 3,
            })
        );

        assert_eq!(
            parse_answer_callback("answer:-1001:0:1"),
            Some(ParsedAnswerCallback::Legacy {
                group_id: -1001,
                q_idx: 0,
                opt_idx: 1,
            })
        );
        assert_eq!(parse_answer_callback("unban:-1001:123"), None);
        assert_eq!(parse_answer_callback("answer:-1001:bad"), None);
    }

    #[test]
    fn question_text_shows_progress_and_time_limit() {
        let text = format_question_text(2, 8, 6, 53, "测试题目？");
        assert!(text.contains("第 3/8 题"));
        assert!(text.contains("80 秒"));
        assert!(text.contains("53 秒"));
        assert!(text.contains("≥ 6 题"));
        assert!(text.contains("测试题目？"));
    }

    #[test]
    fn quiz_session_deserializes_without_optional_fields() {
        let raw = r#"{"question_indices":[0,1,2,3,4,5,6,7],"pass_threshold":6,"current_step":2,"correct_count":1}"#;
        let session: QuizSession = serde_json::from_str(raw).expect("deserialize");
        assert_eq!(session.current_step, 2);
        assert_eq!(session.correct_count, 1);
        assert_eq!(session.quiz_msg_id, None);
        assert_eq!(session.final_opt_idx, None);
    }
}
