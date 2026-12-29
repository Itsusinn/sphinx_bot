use std::cmp::Ordering;
use std::time::Duration;

use futures::lock::Mutex;
use serde::{Deserialize, Serialize};
use turingram::client::{Client, worker_0_8::Executor};
use turingram::methods::SendMessage;
use turingram::types::{InlineKeyboardButton, InlineKeyboardButtonKind, ReplyMarkup};
use worker::*;

use crate::quiz::{
    QUIZ_QUESTION_COUNT, QuizSession, QuizStepEffect, VERIFICATION_TIMEOUT_MS, is_expired,
    pass_threshold_for,
};
use crate::{
    BanChatMember, ChatPermissions, DeleteMessage, GetChatMember, RestrictChatMember,
    SetChatMemberTag, alarm_at, send_message,
};

const RECOVERY_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct MembershipJoin {
    // Telegram can reset update IDs after a week without updates.
    pub date: i64,
    pub update_id: u32,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct JoinRequest {
    pub chat_id: i64,
    pub user_id: i64,
    pub join_id: u32,
    #[serde(default)]
    pub membership_join: Option<MembershipJoin>,
    pub display_name: String,
    pub bot_username: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct StartQuizRequest {
    pub chat_id: i64,
    pub user_id: i64,
    pub bank_len: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum StartQuizOutcome {
    Active {
        attempt: u32,
        step: usize,
        total: usize,
        pass_threshold: usize,
        q_idx: usize,
        correct_count: usize,
        deadline_ms: Option<u64>,
        previous_msg_id: Option<u32>,
    },
    TimedOut,
    NotPending,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct SetQuizMsgRequest {
    pub chat_id: i64,
    pub user_id: i64,
    pub attempt: u32,
    pub message_id: u32,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct SpamWatchConsumeRequest {
    pub chat_id: i64,
    pub user_id: i64,
    pub message_id: u32,
    pub is_edit: bool,
    pub limit: u32,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct AnswerRequest {
    pub chat_id: i64,
    pub user_id: i64,
    pub attempt: u32,
    pub step: usize,
    pub q_idx: usize,
    pub opt_idx: usize,
    pub correct: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum AnswerOutcome {
    NextQuestion {
        attempt: u32,
        step: usize,
        total: usize,
        pass_threshold: usize,
        next_q_idx: usize,
        correct_count: usize,
        answered_correct: bool,
        deadline_ms: Option<u64>,
    },
    Verified {
        correct_count: usize,
        total: usize,
        pass_threshold: usize,
    },
    Banned {
        correct_count: usize,
        total: usize,
        pass_threshold: usize,
    },
    TimedOut,
    StaleStep {
        current_step: usize,
        total: usize,
        current_quiz_msg_id: Option<u32>,
    },
    AlreadyResolved,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum Decision {
    Initializing,
    Pending,
    Verifying,
    Verified,
    Banning,
    Banned,
    Inactive,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Watch {
    pub(crate) chat_id: i64,
    pub(crate) user_id: i64,
    pub(crate) join_id: u32,
    #[serde(default)]
    pub(crate) membership_join: Option<MembershipJoin>,
    pub(crate) msg_id: u32,
    pub(crate) decision: Decision,
    pub(crate) ban_until: u64,
    #[serde(default)]
    pub(crate) join: Option<JoinRequest>,
    #[serde(default)]
    pub(crate) pending_registered: bool,
    #[serde(default)]
    pub(crate) restricted: bool,
    #[serde(default)]
    pub(crate) tagged: bool,
    #[serde(default)]
    pub(crate) deadline_ms: Option<u64>,
    #[serde(default)]
    pub(crate) attempt: u32,
    #[serde(default)]
    pub(crate) quiz: Option<QuizSession>,
    #[serde(default)]
    pub(crate) timed_out: bool,
    // Missing on pre-AI records. A present null/undefined is a closed watch
    // and must survive storage round trips without granting a second quota.
    #[serde(
        default,
        deserialize_with = "present_watch",
        skip_serializing_if = "Option::is_none"
    )]
    spam_watch: Option<Option<crate::spam::SpamWatchState>>,
}

fn present_watch<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Option<crate::spam::SpamWatchState>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

impl Watch {
    fn legacy_start_ms(&self, now_ms: u64) -> Option<u64> {
        // The top-level join can refer to a previous membership after a rejoin.
        let membership = match &self.join {
            Some(join) => join.membership_join,
            None => self.membership_join,
        };
        let start = match membership {
            Some(event) => u64::try_from(event.date).ok()?.checked_mul(1000)?,
            None => {
                // Before the quiz introduced attempt numbers, the timeout was 120s.
                let timeout_ms = if self.attempt == 0 { 120_000 } else { 80_000 };
                self.deadline_ms?.checked_sub(timeout_ms)?
            }
        };
        (start > 0 && start <= now_ms).then_some(start)
    }
}

#[derive(Deserialize, Serialize, PartialEq)]
pub(crate) enum Resolution {
    Verified,
    Banned,
    AlreadyResolved,
}

/// The single owner of registration, verification, and timeout for a group/user.
/// A Durable Object can interleave requests during external I/O, so the mutex
/// must remain held across Telegram calls as well as storage operations.
#[durable_object]
pub struct UserWatchDO {
    state: State,
    env: Env,
    operation: Mutex<()>,
}

impl UserWatchDO {
    async fn load(&self) -> Result<Option<Watch>> {
        if let Some(watch) = self.state.storage().get("watch").await? {
            return Ok(Some(watch));
        }
        // Existing alarms created before the state-machine migration still work.
        let chat_id = self.state.storage().get("chat_id").await?.unwrap_or(0);
        let user_id = self.state.storage().get("user_id").await?.unwrap_or(0);
        if chat_id == 0 || user_id == 0 {
            return Ok(None);
        }
        Ok(Some(Watch {
            chat_id,
            user_id,
            join_id: 0,
            membership_join: None,
            msg_id: self.state.storage().get("msg_id").await?.unwrap_or(0),
            decision: Decision::Pending,
            ban_until: 0,
            join: None,
            pending_registered: false,
            restricted: false,
            tagged: false,
            deadline_ms: None,
            attempt: 0,
            quiz: None,
            timed_out: false,
            spam_watch: Some(None),
        }))
    }

    async fn save(&self, watch: &Watch) -> Result<()> {
        self.state.storage().put("watch", watch).await
    }

    fn bot(&self) -> Result<Client<Executor>> {
        Ok(Client::new(
            Executor::new(),
            self.env
                .var("TELEGRAM_BOT_TOKEN")?
                .to_string()
                .trim()
                .to_string(),
        ))
    }

    fn quiz_seed(watch: &Watch, now_ms: u64) -> u64 {
        let random_bits = worker::js_sys::Math::random().to_bits();
        now_ms
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ random_bits.rotate_left(17)
            ^ (watch.user_id as u64).rotate_left(7)
            ^ (watch.chat_id as u64).rotate_right(13)
            ^ ((watch.join_id as u64) << 32)
            ^ (watch.attempt as u64)
    }

    async fn cleanup(&self, bot: &Client<Executor>, watch: &Watch) -> Result<()> {
        // A terminal decision stays persisted if cleanup fails. Leave its alarm
        // available to retry cleanup without repeating the membership mutation.
        crate::auth_remove_pending(&self.env, watch.user_id, watch.chat_id)
            .await
            .map_err(api_error)?;
        if watch.msg_id != 0 {
            if let Err(error) = bot
                .execute(DeleteMessage {
                    chat_id: watch.chat_id,
                    message_id: watch.msg_id,
                })
                .await
            {
                // Delete permission is optional; a missing/already-deleted
                // welcome message must not prevent membership resolution.
                console_error!("UserWatchDO: welcome message cleanup failed: {:?}", error);
            }
        }
        self.state.storage().delete_alarm().await?;
        Ok(())
    }

    async fn join(&self, join: JoinRequest) -> Result<Response> {
        if join.chat_id == 0
            || join.user_id == 0
            || (join.join_id == 0 && join.membership_join.is_none())
        {
            return Response::error("Missing join target or event identifier", 400);
        }
        let previous = self.load().await?;
        let ordering = previous.as_ref().map(|watch| match join.membership_join {
            Some(event) => watch.membership_join.cmp(&Some(event)),
            None => watch.join_id.cmp(&join.join_id),
        });
        let mut watch = match (ordering, previous) {
            (Some(Ordering::Greater), _) => return Response::ok("Already registered"),
            (Some(Ordering::Equal), Some(watch)) => {
                if watch.decision != Decision::Initializing {
                    return Response::ok("Already registered");
                }
                watch
            }
            (_, previous) => {
                let next_attempt = previous
                    .as_ref()
                    .map_or(1, |watch| watch.attempt.wrapping_add(1).max(1));
                Watch {
                    chat_id: join.chat_id,
                    user_id: join.user_id,
                    join_id: if join.membership_join.is_some() {
                        previous.as_ref().map_or(0, |watch| watch.join_id)
                    } else {
                        join.join_id
                    },
                    membership_join: join
                        .membership_join
                        .or_else(|| previous.and_then(|watch| watch.membership_join)),
                    msg_id: 0,
                    decision: Decision::Initializing,
                    ban_until: 0,
                    join: None,
                    pending_registered: false,
                    restricted: false,
                    tagged: false,
                    deadline_ms: None,
                    attempt: next_attempt,
                    quiz: None,
                    timed_out: false,
                    spam_watch: Some(None),
                }
            }
        };
        // Keep everything needed for recovery without another webhook delivery.
        watch.join = Some(join);
        self.save(&watch).await?;
        self.initialize(&mut watch).await?;
        Response::ok("Scheduled")
    }

    async fn initialize(&self, watch: &mut Watch) -> Result<()> {
        // Schedule recovery before any external operation. An HTTP error must
        // not leave a partially restricted user without a future attempt.
        self.state.storage().set_alarm(RECOVERY_INTERVAL).await?;
        let join = watch
            .join
            .clone()
            .ok_or_else(|| Error::RustError("Missing registration recovery data".into()))?;
        let bot = self.bot()?;
        if !watch.pending_registered {
            crate::auth_add_pending(&self.env, watch.user_id, watch.chat_id)
                .await
                .map_err(api_error)?;
            watch.pending_registered = true;
            self.save(watch).await?;
        }
        if !watch.restricted {
            bot.execute(RestrictChatMember {
                chat_id: watch.chat_id,
                user_id: watch.user_id,
                permissions: ChatPermissions::all(false),
                // A failed setup must not silently grant access after one hour.
                // The 80-second verification alarm owns resolution of this ban.
                until_date: None,
                use_independent_chat_permissions: None,
            })
            .await
            .map_err(api_error)?;
            watch.restricted = true;
            self.save(watch).await?;
        }
        if !watch.tagged {
            bot.execute(SetChatMemberTag {
                chat_id: watch.chat_id,
                user_id: watch.user_id,
                tag: Some("suspending".to_string()),
            })
            .await
            .map_err(api_error)?;
            watch.tagged = true;
            self.save(watch).await?;
        }
        if watch.msg_id == 0 {
            let total = crate::question_bank_len().min(QUIZ_QUESTION_COUNT);
            let threshold = pass_threshold_for(total);
            let timeout_secs = VERIFICATION_TIMEOUT_MS / 1000;
            let welcome_text = if total > 0 {
                format!(
                    "👋 欢迎 {} 加入群组！\n\n请在 {} 秒内点击下方按钮完成验证（连续回答 {} 道题，答对 {} 道及以上通过）。\nWelcome! Please verify within {}s ({} questions, pass ≥ {}).",
                    join.display_name, timeout_secs, total, threshold, timeout_secs, total, threshold
                )
            } else {
                format!(
                    "👋 欢迎 {} 加入群组！\n\n请点击下方按钮进行身份验证。\nWelcome! Please verify your identity.",
                    join.display_name
                )
            };
            let message = send_message(&bot, &self.env, SendMessage {
                chat_id: watch.chat_id,
                text: welcome_text,
                parse_mode: None, entities: None, reply_parameters: None,
                reply_markup: Some(ReplyMarkup::InlineKeyboard { inline_keyboard: vec![vec![InlineKeyboardButton {
                    text: "🔐 验证身份".to_string(),
                    kind: InlineKeyboardButtonKind::Url { url: format!("https://t.me/{}?start=verify_{}", join.bot_username, watch.chat_id) },
                }]] }),
            }).await.map_err(api_error)?;
            watch.msg_id = message.id;
            self.save(watch).await?;
        }
        let deadline = *watch
            .deadline_ms
            .get_or_insert_with(|| Date::now().as_millis() + VERIFICATION_TIMEOUT_MS);
        self.save(watch).await?;
        self.state.storage().set_alarm(alarm_at(deadline)).await?;
        watch.decision = Decision::Pending;
        self.save(watch).await
    }

    /// Persist the selected outcome before any external mutation. After an
    /// eviction/restart, resume that outcome instead of choosing its opposite
    /// from a changed or already-cleared Telegram tag.
    async fn apply(&self, bot: &Client<Executor>, watch: &mut Watch) -> Result<Resolution> {
        let resolution = match watch.decision {
            Decision::Verifying => {
                crate::verify_user(bot, watch.chat_id, watch.user_id)
                    .await
                    .map_err(api_error)?;
                watch.decision = Decision::Verified;
                let spam_cfg = crate::spam::SpamConfig::from_env(&self.env);
                watch.spam_watch = Some(crate::spam::SpamWatchState::new_if_applicable(
                    spam_cfg.message_limit,
                    spam_cfg.watch_ttl_secs,
                    Date::now().as_millis(),
                ));
                Resolution::Verified
            }
            Decision::Banning => {
                // Keep the pending tag and index until Telegram confirms the
                // ban. Banned users are no longer regular tagged members, so
                // do not require a separate tag mutation after banning them.
                let now = Date::now().as_millis() / 1000;
                if watch.ban_until <= now + 30 {
                    // Telegram treats dates less than 30 seconds away as a
                    // permanent ban. A prolonged outage must never turn the
                    // intended one-week ban into a permanent one. Only renew
                    // an expired/unsafe window; ordinary retries keep it fixed.
                    watch.ban_until = now + 7 * 24 * 3600;
                    self.save(watch).await?;
                }
                bot.execute(BanChatMember {
                    chat_id: watch.chat_id,
                    user_id: watch.user_id,
                    until_date: Some(watch.ban_until),
                })
                .await
                .map_err(api_error)?;
                watch.decision = Decision::Banned;
                Resolution::Banned
            }
            _ => return Ok(Resolution::AlreadyResolved),
        };
        self.save(watch).await?;
        self.cleanup(bot, watch).await?;
        Ok(resolution)
    }

    async fn ensure_suspending(
        &self,
        bot: &Client<Executor>,
        watch: &mut Watch,
    ) -> Result<bool> {
        let member = bot
            .execute(GetChatMember {
                chat_id: watch.chat_id,
                user_id: watch.user_id,
            })
            .await
            .map_err(api_error)?;
        if member.get("tag").and_then(|v| v.as_str()) != Some("suspending") {
            watch.decision = Decision::Inactive;
            self.save(watch).await?;
            self.cleanup(bot, watch).await?;
            return Ok(false);
        }
        Ok(true)
    }

    async fn timeout_pending(
        &self,
        bot: &Client<Executor>,
        watch: &mut Watch,
        now_ms: u64,
    ) -> Result<bool> {
        if !self.ensure_suspending(bot, watch).await? {
            return Ok(false);
        }
        watch.decision = Decision::Banning;
        watch.timed_out = true;
        watch.ban_until = now_ms / 1000 + 7 * 24 * 3600;
        self.save(watch).await?;
        self.apply(bot, watch).await?;
        Ok(true)
    }

    async fn start_quiz(&self, req: StartQuizRequest) -> Result<Response> {
        let Some(mut watch) = self.load().await? else {
            return Response::from_json(&StartQuizOutcome::NotPending);
        };
        if watch.chat_id != req.chat_id || watch.user_id != req.user_id {
            return Response::error("watch target mismatch", 400);
        }
        let bot = self.bot()?;
        let now_ms = Date::now().as_millis();
        match watch.decision {
            Decision::Pending => {
                if is_expired(watch.deadline_ms, now_ms) {
                    let outcome = if self.timeout_pending(&bot, &mut watch, now_ms).await? {
                        StartQuizOutcome::TimedOut
                    } else {
                        StartQuizOutcome::NotPending
                    };
                    return Response::from_json(&outcome);
                }
                if watch.quiz.is_none() {
                    let seed = Self::quiz_seed(&watch, now_ms);
                    let Some(session) = QuizSession::new(req.bank_len, seed) else {
                        return Response::from_json(&StartQuizOutcome::NotPending);
                    };
                    watch.quiz = Some(session);
                    self.save(&watch).await?;
                }
                let Some(quiz) = watch.quiz.as_ref() else {
                    return Response::from_json(&StartQuizOutcome::NotPending);
                };
                let Some(q_idx) = quiz.current_question_index() else {
                    return Response::from_json(&StartQuizOutcome::NotPending);
                };
                Response::from_json(&StartQuizOutcome::Active {
                    attempt: watch.attempt,
                    step: quiz.current_step,
                    total: quiz.total(),
                    pass_threshold: quiz.pass_threshold,
                    q_idx,
                    correct_count: quiz.correct_count,
                    deadline_ms: watch.deadline_ms,
                    previous_msg_id: quiz.quiz_msg_id,
                })
            }
            Decision::Banning if watch.timed_out => {
                self.apply(&bot, &mut watch).await?;
                Response::from_json(&StartQuizOutcome::TimedOut)
            }
            Decision::Banned if watch.timed_out => {
                self.cleanup(&bot, &watch).await?;
                Response::from_json(&StartQuizOutcome::TimedOut)
            }
            _ => Response::from_json(&StartQuizOutcome::NotPending),
        }
    }

    async fn set_quiz_msg(&self, req: SetQuizMsgRequest) -> Result<Response> {
        let Some(mut watch) = self.load().await? else {
            return Response::ok("Ignored");
        };
        if watch.chat_id != req.chat_id || watch.user_id != req.user_id {
            return Response::error("watch target mismatch", 400);
        }
        if watch.decision == Decision::Pending
            && watch.attempt == req.attempt
            && let Some(quiz) = watch.quiz.as_mut()
        {
            quiz.quiz_msg_id = Some(req.message_id);
            self.save(&watch).await?;
        }
        Response::ok("OK")
    }

    async fn answer(&self, req: AnswerRequest) -> Result<Response> {
        let Some(mut watch) = self.load().await? else {
            return Response::from_json(&AnswerOutcome::AlreadyResolved);
        };
        if watch.chat_id != req.chat_id || watch.user_id != req.user_id {
            return Response::error("watch target mismatch", 400);
        }
        let bot = self.bot()?;
        let now_ms = Date::now().as_millis();

        match watch.decision {
            Decision::Pending => {
                let Some(quiz) = watch.quiz.as_ref() else {
                    if is_expired(watch.deadline_ms, now_ms) {
                        let outcome = if self.timeout_pending(&bot, &mut watch, now_ms).await? {
                            AnswerOutcome::TimedOut
                        } else {
                            AnswerOutcome::AlreadyResolved
                        };
                        return Response::from_json(&outcome);
                    }
                    return Response::from_json(&AnswerOutcome::AlreadyResolved);
                };

                match quiz.evaluate_answer(
                    watch.attempt,
                    req.attempt,
                    req.step,
                    req.q_idx,
                    req.opt_idx,
                    req.correct,
                    watch.deadline_ms,
                    now_ms,
                ) {
                    QuizStepEffect::Stale {
                        current_step,
                        total,
                        current_quiz_msg_id,
                    } => Response::from_json(&AnswerOutcome::StaleStep {
                        current_step,
                        total,
                        current_quiz_msg_id,
                    }),
                    QuizStepEffect::TimedOut => {
                        let outcome = if self.timeout_pending(&bot, &mut watch, now_ms).await? {
                            AnswerOutcome::TimedOut
                        } else {
                            AnswerOutcome::AlreadyResolved
                        };
                        Response::from_json(&outcome)
                    }
                    QuizStepEffect::Advance {
                        next_step,
                        total,
                        pass_threshold,
                        next_q_idx,
                        correct_count,
                        answered_correct,
                    } => {
                        if let Some(quiz_mut) = watch.quiz.as_mut() {
                            quiz_mut.apply_advance(next_step, correct_count);
                        }
                        self.save(&watch).await?;
                        Response::from_json(&AnswerOutcome::NextQuestion {
                            attempt: watch.attempt,
                            step: next_step,
                            total,
                            pass_threshold,
                            next_q_idx,
                            correct_count,
                            answered_correct,
                            deadline_ms: watch.deadline_ms,
                        })
                    }
                    QuizStepEffect::ReadyToSettle {
                        new_correct_count,
                        total,
                        pass_threshold,
                        passed,
                        opt_idx,
                    } => {
                        if !self.ensure_suspending(&bot, &mut watch).await? {
                            return Response::from_json(&AnswerOutcome::AlreadyResolved);
                        }
                        if let Some(quiz_mut) = watch.quiz.as_mut() {
                            quiz_mut.apply_final(new_correct_count, opt_idx);
                        }
                        watch.decision = if passed {
                            Decision::Verifying
                        } else {
                            Decision::Banning
                        };
                        watch.timed_out = false;
                        watch.ban_until = now_ms / 1000 + 7 * 24 * 3600;
                        self.save(&watch).await?;
                        let outcome = match self.apply(&bot, &mut watch).await? {
                            Resolution::Verified => AnswerOutcome::Verified {
                                correct_count: new_correct_count,
                                total,
                                pass_threshold,
                            },
                            Resolution::Banned => AnswerOutcome::Banned {
                                correct_count: new_correct_count,
                                total,
                                pass_threshold,
                            },
                            Resolution::AlreadyResolved => AnswerOutcome::AlreadyResolved,
                        };
                        Response::from_json(&outcome)
                    }
                }
            }
            Decision::Verifying => {
                let retry_info = if watch.attempt == req.attempt {
                    watch.quiz.as_ref().and_then(|quiz| {
                        quiz.is_retry_of_final(req.step, req.q_idx, req.opt_idx)
                            .then_some((quiz.correct_count, quiz.total(), quiz.pass_threshold))
                    })
                } else {
                    None
                };
                if let Some((correct_count, total, pass_threshold)) = retry_info {
                    let outcome = match self.apply(&bot, &mut watch).await? {
                        Resolution::Verified => AnswerOutcome::Verified {
                            correct_count,
                            total,
                            pass_threshold,
                        },
                        _ => AnswerOutcome::AlreadyResolved,
                    };
                    Response::from_json(&outcome)
                } else {
                    Response::from_json(&AnswerOutcome::AlreadyResolved)
                }
            }
            Decision::Banning => {
                if watch.timed_out {
                    if watch.attempt == req.attempt {
                        self.apply(&bot, &mut watch).await?;
                        return Response::from_json(&AnswerOutcome::TimedOut);
                    }
                    return Response::from_json(&AnswerOutcome::AlreadyResolved);
                }
                let retry_info = if watch.attempt == req.attempt {
                    watch.quiz.as_ref().and_then(|quiz| {
                        quiz.is_retry_of_final(req.step, req.q_idx, req.opt_idx)
                            .then_some((quiz.correct_count, quiz.total(), quiz.pass_threshold))
                    })
                } else {
                    None
                };
                if let Some((correct_count, total, pass_threshold)) = retry_info {
                    let outcome = match self.apply(&bot, &mut watch).await? {
                        Resolution::Banned => AnswerOutcome::Banned {
                            correct_count,
                            total,
                            pass_threshold,
                        },
                        _ => AnswerOutcome::AlreadyResolved,
                    };
                    Response::from_json(&outcome)
                } else {
                    Response::from_json(&AnswerOutcome::AlreadyResolved)
                }
            }
            Decision::Verified | Decision::Banned | Decision::Inactive => {
                self.cleanup(&bot, &watch).await?;
                Response::from_json(&AnswerOutcome::AlreadyResolved)
            }
            Decision::Initializing => Response::from_json(&AnswerOutcome::AlreadyResolved),
        }
    }

    async fn resolve(&self, chat_id: i64, user_id: i64, correct: bool) -> Result<Response> {
        let Some(mut watch) = self.load().await? else {
            return Response::from_json(&Resolution::AlreadyResolved);
        };
        if watch.chat_id != chat_id || watch.user_id != user_id {
            return Response::error("watch target mismatch", 400);
        }
        let bot = self.bot()?;
        let now_ms = Date::now().as_millis();
        match watch.decision {
            Decision::Pending => {
                if !self.ensure_suspending(&bot, &mut watch).await? {
                    return Response::from_json(&Resolution::AlreadyResolved);
                }
                let expired = is_expired(watch.deadline_ms, now_ms);
                let allow = correct && !expired;
                watch.decision = if allow {
                    Decision::Verifying
                } else {
                    Decision::Banning
                };
                watch.timed_out = expired;
                watch.ban_until = now_ms / 1000 + 7 * 24 * 3600;
                self.save(&watch).await?;
            }
            Decision::Verifying if correct => {}
            Decision::Banning if !correct || watch.timed_out => {}
            Decision::Verified | Decision::Banned | Decision::Inactive => {
                self.cleanup(&bot, &watch).await?;
                return Response::from_json(&Resolution::AlreadyResolved);
            }
            _ => return Response::from_json(&Resolution::AlreadyResolved),
        }
        Response::from_json(&self.apply(&bot, &mut watch).await?)
    }

    async fn spam_watch_consume(&self, req: SpamWatchConsumeRequest) -> Result<Response> {
        let Some(mut watch) = self.load().await? else {
            return Response::from_json(&crate::spam::SpamWatchDecision::Skip {
                reason: crate::spam::SpamWatchSkipReason::NotWatched,
            });
        };
        if watch.chat_id != req.chat_id || watch.user_id != req.user_id {
            return Response::error("watch target mismatch", 400);
        }
        if watch.decision != Decision::Verified {
            return Response::from_json(&crate::spam::SpamWatchDecision::Skip {
                reason: crate::spam::SpamWatchSkipReason::NotVerified,
            });
        }
        let now_ms = Date::now().as_millis();
        let legacy = watch.spam_watch.is_none();
        if legacy {
            let ttl = crate::spam::SpamConfig::from_env(&self.env).watch_ttl_secs;
            let Some(start) = watch.legacy_start_ms(now_ms) else {
                return Response::from_json(&crate::spam::SpamWatchDecision::Skip {
                    reason: crate::spam::SpamWatchSkipReason::UnknownJoinTime,
                });
            };
            watch.spam_watch = Some(crate::spam::SpamWatchState::new_if_applicable(
                req.limit, ttl, start,
            ));
        }
        let (decision, mutated) = crate::spam::consume_watch_slot(
            watch.spam_watch.get_or_insert(None),
            req.message_id,
            req.is_edit,
            req.limit,
            now_ms,
        );
        if legacy || mutated {
            self.save(&watch).await?;
        }
        Response::from_json(&decision)
    }

    async fn alarm_attempt(&self) -> Result<Response> {
        let Some(mut watch) = self.load().await? else {
            return Response::ok("No target");
        };
        if watch.decision == Decision::Pending
            && let Some(deadline) = watch.deadline_ms
            && deadline > Date::now().as_millis()
        {
            // A delayed alarm from an older registration/retry can reach a
            // fresh pending cycle. Preserve its original absolute deadline.
            self.state.storage().set_alarm(alarm_at(deadline)).await?;
            return Response::ok("Waiting for verification deadline");
        }
        let bot = self.bot()?;
        match watch.decision {
            Decision::Pending => {
                if !self.ensure_suspending(&bot, &mut watch).await? {
                    return Response::ok("Inactive");
                }
                watch.decision = Decision::Banning;
                watch.timed_out = true;
                watch.ban_until = Date::now().as_millis() / 1000 + 7 * 24 * 3600;
                self.save(&watch).await?;
            }
            Decision::Verifying | Decision::Banning => {}
            Decision::Verified | Decision::Banned | Decision::Inactive => {
                self.cleanup(&bot, &watch).await?;
                return Response::ok("Already resolved");
            }
            Decision::Initializing => {
                self.initialize(&mut watch).await?;
                return Response::ok("Initialized");
            }
        }
        self.apply(&bot, &mut watch).await?;
        Response::ok("Done")
    }
}

fn api_error(error: impl std::fmt::Display) -> Error {
    Error::RustError(error.to_string())
}

impl DurableObject for UserWatchDO {
    fn new(state: State, env: Env) -> Self {
        Self {
            state,
            env,
            operation: Mutex::new(()),
        }
    }

    async fn fetch(&self, mut req: Request) -> Result<Response> {
        let _operation = self.operation.lock().await;
        let url = req.url()?;
        match url.path() {
            "/join" => self.join(req.json().await?).await,
            "/start_quiz" => self.start_quiz(req.json().await?).await,
            "/set_quiz_msg" => self.set_quiz_msg(req.json().await?).await,
            "/answer" => self.answer(req.json().await?).await,
            "/spam_watch_consume" => self.spam_watch_consume(req.json().await?).await,
            "/resolve" => {
                let parameter = |name| {
                    url.query_pairs()
                        .find(|(k, _)| k == name)
                        .map(|(_, v)| v.into_owned())
                        .unwrap_or_default()
                };
                let chat_id = parameter("chat_id").parse().unwrap_or(0);
                let user_id = parameter("user_id").parse().unwrap_or(0);
                let correct = match parameter("correct").as_str() {
                    "true" => true,
                    "false" => false,
                    _ => return Response::error("correct must be true or false", 400),
                };
                self.resolve(chat_id, user_id, correct).await
            }
            _ => Response::error("unknown action", 404),
        }
    }

    async fn alarm(&self) -> Result<Response> {
        let _operation = self.operation.lock().await;
        match self.alarm_attempt().await {
            Ok(response) => Ok(response),
            Err(error) => {
                console_error!("UserWatchDO: alarm failed, retrying in 30s: {:?}", error);
                // Explicitly schedule each retry so a downstream outage cannot
                // exhaust Cloudflare's six automatic retries. If storage itself
                // cannot schedule the retry, propagate that error for the
                // platform's native retry mechanism instead of acknowledging it.
                self.state.storage().set_alarm(RECOVERY_INTERVAL).await?;
                Response::error("Recovery scheduled", 503)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_watch_json_deserializes_with_defaults() {
        // Matches pre-upgrade Watch structure stored in UserWatchDO SQLite storage.
        let legacy_json = r#"{
            "chat_id": -1001234567890,
            "user_id": 987654321,
            "join_id": 42,
            "membership_join": {"date": 1700000000, "update_id": 99},
            "msg_id": 100,
            "decision": "Pending",
            "ban_until": 0,
            "pending_registered": true,
            "restricted": true,
            "tagged": true,
            "deadline_ms": 1700000120000
        }"#;
        let watch: Watch = serde_json::from_str(legacy_json).expect("legacy watch must parse");
        assert_eq!(watch.chat_id, -1001234567890);
        assert_eq!(watch.user_id, 987654321);
        assert_eq!(watch.decision, Decision::Pending);
        assert_eq!(watch.deadline_ms, Some(1700000120000));
        assert_eq!(watch.attempt, 0);
        assert_eq!(watch.quiz, None);
        assert!(!watch.timed_out);
        assert_eq!(watch.spam_watch, None);
    }

    #[test]
    fn watch_with_quiz_session_roundtrips_cleanly() {
        let mut session = QuizSession::new(18, 777).expect("session");
        session.quiz_msg_id = Some(555);
        session.apply_advance(3, 2);

        let spam_watch = crate::spam::SpamWatchState::new_if_applicable(5, 604_800, 1700000090000);
        let watch = Watch {
            chat_id: -1001,
            user_id: 2002,
            join_id: 10,
            membership_join: Some(MembershipJoin {
                date: 1700000000,
                update_id: 11,
            }),
            msg_id: 300,
            decision: Decision::Pending,
            ban_until: 0,
            join: None,
            pending_registered: true,
            restricted: true,
            tagged: true,
            deadline_ms: Some(1700000080000),
            attempt: 2,
            quiz: Some(session.clone()),
            timed_out: false,
            spam_watch: Some(spam_watch.clone()),
        };

        let encoded = serde_json::to_string(&watch).expect("serialize");
        let decoded: Watch = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded.attempt, 2);
        assert_eq!(decoded.quiz, Some(session));
        assert!(!decoded.timed_out);
        assert_eq!(decoded.deadline_ms, Some(1700000080000));
        assert_eq!(decoded.spam_watch, Some(spam_watch));
    }
}
