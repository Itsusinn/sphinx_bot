use std::cmp::Ordering;
use std::time::Duration;

use futures::lock::Mutex;
use serde::{Deserialize, Serialize};
use turingram::client::{Client, worker_0_8::Executor};
use turingram::methods::SendMessage;
use turingram::types::{InlineKeyboardButton, InlineKeyboardButtonKind, ReplyMarkup};
use worker::*;

use crate::{
    BanChatMember, ChatPermissions, DeleteMessage, GetChatMember, RestrictChatMember,
    SetChatMemberTag,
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

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
enum Decision {
    Initializing,
    Pending,
    Verifying,
    Verified,
    Banning,
    Banned,
    Inactive,
}

#[derive(Deserialize, Serialize)]
struct Watch {
    chat_id: i64,
    user_id: i64,
    join_id: u32,
    #[serde(default)]
    membership_join: Option<MembershipJoin>,
    msg_id: u32,
    decision: Decision,
    ban_until: u64,
    #[serde(default)]
    join: Option<JoinRequest>,
    #[serde(default)]
    pending_registered: bool,
    #[serde(default)]
    restricted: bool,
    #[serde(default)]
    tagged: bool,
    #[serde(default)]
    deadline_ms: Option<u64>,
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
            (_, previous) => Watch {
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
            },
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
                // The two-minute verification alarm owns resolution of this ban.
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
            let message = bot.execute(SendMessage {
                chat_id: watch.chat_id,
                text: format!("👋 欢迎 {} 加入群组！\n\n请点击下方按钮进行身份验证。\nWelcome! Please verify your identity.", join.display_name),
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
            .get_or_insert_with(|| Date::now().as_millis() + 120_000);
        self.save(watch).await?;
        self.state.storage().set_alarm(deadline as i64).await?;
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

    async fn resolve(&self, chat_id: i64, user_id: i64, correct: bool) -> Result<Response> {
        let Some(mut watch) = self.load().await? else {
            return Response::from_json(&Resolution::AlreadyResolved);
        };
        if watch.chat_id != chat_id || watch.user_id != user_id {
            return Response::error("watch target mismatch", 400);
        }
        let bot = self.bot()?;
        match watch.decision {
            Decision::Pending => {
                let member = bot
                    .execute(GetChatMember { chat_id, user_id })
                    .await
                    .map_err(api_error)?;
                if member.get("tag").and_then(|v| v.as_str()) != Some("suspending") {
                    watch.decision = Decision::Inactive;
                    self.save(&watch).await?;
                    self.cleanup(&bot, &watch).await?;
                    return Response::from_json(&Resolution::AlreadyResolved);
                }
                watch.decision = if correct {
                    Decision::Verifying
                } else {
                    Decision::Banning
                };
                watch.ban_until = Date::now().as_millis() / 1000 + 7 * 24 * 3600;
                self.save(&watch).await?;
            }
            Decision::Verifying if correct => {}
            Decision::Banning if !correct => {}
            Decision::Verified | Decision::Banned | Decision::Inactive => {
                self.cleanup(&bot, &watch).await?;
                return Response::from_json(&Resolution::AlreadyResolved);
            }
            _ => return Response::from_json(&Resolution::AlreadyResolved),
        }
        Response::from_json(&self.apply(&bot, &mut watch).await?)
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
            self.state.storage().set_alarm(deadline as i64).await?;
            return Response::ok("Waiting for verification deadline");
        }
        let bot = self.bot()?;
        match watch.decision {
            Decision::Pending => {
                let member = bot
                    .execute(GetChatMember {
                        chat_id: watch.chat_id,
                        user_id: watch.user_id,
                    })
                    .await
                    .map_err(api_error)?;
                if member.get("tag").and_then(|v| v.as_str()) != Some("suspending") {
                    watch.decision = Decision::Inactive;
                    self.save(&watch).await?;
                    self.cleanup(&bot, &watch).await?;
                    return Response::ok("Inactive");
                }
                watch.decision = Decision::Banning;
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
