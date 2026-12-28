use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use turingram::client::{Client, worker_0_8::Executor};
use turingram::methods::{AnswerCallbackQuery, SendMessage};
use turingram::types::{
    InlineKeyboardButton, InlineKeyboardButtonKind, MessageKind, ParseMode, ReplyMarkup, True,
    Update, UpdateKind,
};
mod auth_hub;
mod durable;
mod message_cleanup;
mod quiz;
mod spam;

// Keep these alive for wasm-bindgen Durable Object exports
#[allow(unused_imports)]
use auth_hub::AuthHub;
#[allow(unused_imports)]
use durable::UserWatchDO;
#[allow(unused_imports)]
use message_cleanup::MessageCleanup;
use message_cleanup::send_message;

use worker::*;

fn alarm_at(deadline_ms: u64) -> ScheduledTime {
    ScheduledTime::new(Date::new(DateInit::Millis(deadline_ms)).into())
}

#[derive(Debug, Serialize)]
struct ChatPermissions {
    #[serde(skip_serializing_if = "Option::is_none")]
    can_send_messages: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    can_send_audios: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    can_send_documents: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    can_send_photos: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    can_send_videos: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    can_send_video_notes: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    can_send_voice_notes: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    can_send_polls: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    can_send_other_messages: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    can_add_web_page_previews: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    can_react_to_messages: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    can_edit_tag: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    can_change_info: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    can_invite_users: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    can_pin_messages: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    can_manage_topics: Option<bool>,
}

impl ChatPermissions {
    fn all(allowed: bool) -> Self {
        Self {
            can_send_messages: Some(allowed),
            can_send_audios: Some(allowed),
            can_send_documents: Some(allowed),
            can_send_photos: Some(allowed),
            can_send_videos: Some(allowed),
            can_send_video_notes: Some(allowed),
            can_send_voice_notes: Some(allowed),
            can_send_polls: Some(allowed),
            can_send_other_messages: Some(allowed),
            can_add_web_page_previews: Some(allowed),
            can_react_to_messages: Some(allowed),
            can_edit_tag: Some(allowed),
            can_change_info: Some(allowed),
            can_invite_users: Some(allowed),
            can_pin_messages: Some(allowed),
            can_manage_topics: Some(allowed),
        }
    }
}

#[derive(Debug, Serialize)]
struct RestrictChatMember {
    chat_id: i64,
    user_id: i64,
    permissions: ChatPermissions,
    #[serde(skip_serializing_if = "Option::is_none")]
    until_date: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    use_independent_chat_permissions: Option<bool>,
}

impl turingram::methods::Method for RestrictChatMember {
    type Response = True;
    const NAME: &str = "restrictChatMember";
}

#[derive(Debug, Serialize)]
struct SetChatMemberTag {
    chat_id: i64,
    user_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    tag: Option<String>,
}

impl turingram::methods::Method for SetChatMemberTag {
    type Response = True;
    const NAME: &str = "setChatMemberTag";
}

#[derive(Debug, Serialize)]
struct GetChatMember {
    chat_id: i64,
    user_id: i64,
}

impl turingram::methods::Method for GetChatMember {
    type Response = Value;
    const NAME: &str = "getChatMember";
}

#[derive(Debug, Serialize)]
struct BanChatMember {
    chat_id: i64,
    user_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    until_date: Option<u64>,
}

impl turingram::methods::Method for BanChatMember {
    type Response = True;
    const NAME: &str = "banChatMember";
}

#[derive(Debug, Serialize)]
struct UnbanChatMember {
    chat_id: i64,
    user_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    only_if_banned: Option<bool>,
}

impl turingram::methods::Method for UnbanChatMember {
    type Response = True;
    const NAME: &str = "unbanChatMember";
}

#[derive(Debug, Deserialize, Serialize)]
struct DeleteMessage {
    chat_id: i64,
    message_id: u32,
}

impl turingram::methods::Method for DeleteMessage {
    type Response = True;
    const NAME: &str = "deleteMessage";
}

#[derive(Debug, Serialize)]
struct EditMessageReplyMarkup {
    chat_id: i64,
    message_id: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_markup: Option<ReplyMarkup>,
}

impl turingram::methods::Method for EditMessageReplyMarkup {
    type Response = Value;
    const NAME: &str = "editMessageReplyMarkup";
}

#[derive(Debug, Serialize)]
struct EditMessageText {
    chat_id: i64,
    message_id: u32,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parse_mode: Option<ParseMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_markup: Option<ReplyMarkup>,
}

impl turingram::methods::Method for EditMessageText {
    type Response = Value;
    const NAME: &str = "editMessageText";
}

#[derive(Deserialize)]
struct QuestionItem {
    text: String,
    options: Vec<String>,
    correct: Vec<usize>,
}

#[derive(Deserialize)]
struct Config {
    question: Vec<QuestionItem>,
}

fn load_questions() -> Vec<QuestionItem> {
    let bytes = include_bytes!("../config.toml");
    let text = std::str::from_utf8(bytes).expect("config.toml must be valid UTF-8");
    let config: Config = toml::from_str(text).expect("Failed to parse config.toml");
    config.question
}

pub(crate) fn question_bank_len() -> usize {
    load_questions().len()
}

#[derive(Deserialize)]
struct WebhookUpdate {
    chat_member: Option<ChatMemberUpdate>,
    edited_message: Option<turingram::types::Message>,
    #[serde(flatten)]
    update: Update,
}

#[derive(Deserialize)]
struct ChatMemberUpdate {
    chat: turingram::types::Chat,
    date: i64,
    old_chat_member: ChatMemberState,
    new_chat_member: ChatMemberState,
}

#[derive(Deserialize)]
struct ChatMemberState {
    status: String,
    #[serde(default)]
    is_member: bool,
    user: Value,
}

impl ChatMemberState {
    fn is_in_chat(&self) -> bool {
        match self.status.as_str() {
            "creator" | "administrator" | "member" => true,
            "restricted" => self.is_member,
            _ => false,
        }
    }
}

fn extract_spam_candidate(
    msg: &turingram::types::Message,
    monitored_groups: &HashSet<i64>,
    is_edit: bool,
) -> Option<spam::SpamCheckCandidate> {
    if !monitored_groups.contains(&msg.chat.id) {
        return None;
    }
    let from = msg.from.as_ref()?;
    if from.is_bot {
        return None;
    }
    let (source, text) = match &msg.kind {
        MessageKind::Text { text, .. } => {
            if !is_edit && text.starts_with('/') {
                return None;
            }
            if !spam::has_meaningful_text(text) {
                return None;
            }
            let source = if is_edit {
                spam::SpamMessageSource::EditedText
            } else {
                spam::SpamMessageSource::MessageText
            };
            (source, text.clone())
        }
        MessageKind::Other(raw) => {
            let caption = raw.get("caption").and_then(Value::as_str)?;
            if !spam::has_meaningful_text(caption) {
                return None;
            }
            let source = if is_edit {
                spam::SpamMessageSource::EditedCaption
            } else {
                spam::SpamMessageSource::MessageCaption
            };
            (source, caption.to_string())
        }
    };
    Some(spam::SpamCheckCandidate {
        chat_id: msg.chat.id,
        user_id: from.id,
        message_id: msg.id,
        source,
        text,
    })
}

fn schedule_spam_check(
    ctx: &worker::Context,
    env: &Env,
    token: &str,
    candidate: spam::SpamCheckCandidate,
) {
    let cfg = spam::SpamConfig::from_env(env);
    if !cfg.is_active() {
        return;
    }
    let env_bg = env.clone();
    let token_bg = token.trim().to_string();
    ctx.wait_until(async move {
        spam::process_group_message_background(env_bg, token_bg, cfg, candidate).await;
    });
}

#[event(fetch)]
pub async fn main(req: Request, env: Env, ctx: worker::Context) -> worker::Result<Response> {
    if req.method() == Method::Get {
        return Response::ok("Sphinx bot worker is running");
    }
    if req.method() != Method::Post {
        return Response::error("Method not allowed", 405);
    }

    // Authenticate before decoding an update or making any Telegram/DO calls.
    // Do not fall back to accepting unsigned updates when configuration is absent.
    let webhook_secret = match env.secret("TELEGRAM_WEBHOOK_SECRET") {
        Ok(secret) => secret.to_string(),
        Err(_) => return Response::error("TELEGRAM_WEBHOOK_SECRET missing", 500),
    };
    if webhook_secret.is_empty()
        || webhook_secret.len() > 256
        || !webhook_secret
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        return Response::error("TELEGRAM_WEBHOOK_SECRET invalid", 500);
    }
    let supplied_secret = req.headers().get("X-Telegram-Bot-Api-Secret-Token")?;
    if supplied_secret.as_deref() != Some(webhook_secret.as_str()) {
        return Response::error("Forbidden", 403);
    }

    let token = match env.var("TELEGRAM_BOT_TOKEN") {
        Ok(t) => t.to_string(),
        Err(_) => return Response::error("TELEGRAM_BOT_TOKEN missing", 500),
    };

    let monitored_groups: HashSet<i64> = match env.var("MONITORED_GROUPS") {
        Ok(v) => v
            .to_string()
            .split(',')
            .filter_map(|s| s.trim().parse::<i64>().ok())
            .collect(),
        Err(_) => {
            console_log!("MONITORED_GROUPS not set — monitoring disabled");
            HashSet::new()
        }
    };

    let bot_username = match env.secret("BOT_USERNAME") {
        Ok(v) => v.to_string(),
        Err(_) => return Response::error("BOT_USERNAME missing", 500),
    };

    let questions = load_questions();
    let bot = Client::new(Executor::new(), token.trim().to_string());
    let mut req = req;

    let update: WebhookUpdate = match req.json().await {
        Ok(u) => u,
        Err(e) => {
            console_log!("JSON parse error: {:?}", e);
            return Response::error("Bad request", 400);
        }
    };

    // Telegram can deliver both kinds for one admission. Use the configured
    // source exclusively so a delayed service message cannot restart verification.
    let join_via_membership = env
        .var("JOIN_UPDATE_SOURCE")
        .is_ok_and(|source| source.to_string() == "chat_member");
    if let Some(change) = update.chat_member {
        if join_via_membership
            && monitored_groups.contains(&change.chat.id)
            && !change.old_chat_member.is_in_chat()
            && matches!(
                change.new_chat_member.status.as_str(),
                "member" | "restricted"
            )
            && change.new_chat_member.is_in_chat()
        {
            let admission = durable::MembershipJoin {
                date: change.date,
                update_id: update.update.id,
            };
            if let Err(e) = register_join(
                change.chat.id,
                0,
                Some(admission),
                &change.new_chat_member.user,
                &bot_username,
                &env,
            )
            .await
            {
                console_error!("chat_member registration error: {:?}", e);
                return Response::error("Update processing failed", 503);
            }
        }
        return Response::ok("OK");
    }

    if let Some(edited) = update.edited_message {
        if let Some(candidate) = extract_spam_candidate(&edited, &monitored_groups, true) {
            schedule_spam_check(&ctx, &env, &token, candidate);
        }
        return Response::ok("OK");
    }

    match update.update.kind {
        UpdateKind::Message(msg) => {
            let chat_id = msg.chat.id;
            let from_id = msg.from.as_ref().map(|u| u.id);
            let spam_candidate = extract_spam_candidate(&msg, &monitored_groups, false);

            match msg.kind {
                MessageKind::Text { text, .. } => {
                    if let Err(e) = handle_text(
                        &bot,
                        chat_id,
                        &text,
                        from_id,
                        &env,
                        &questions,
                        &bot_username,
                    )
                    .await
                    {
                        console_error!("handle_text error: {:?}", e);
                        return Response::error("Update processing failed", 503);
                    }
                }
                MessageKind::Other(raw) if !join_via_membership => {
                    if let Err(e) = handle_service_msg(
                        chat_id,
                        msg.id,
                        &raw,
                        &monitored_groups,
                        &bot_username,
                        &env,
                    )
                    .await
                    {
                        console_error!("handle_service_msg error: {:?}", e);
                        return Response::error("Update processing failed", 503);
                    }
                }
                MessageKind::Other(_) => {}
            }

            if let Some(candidate) = spam_candidate {
                schedule_spam_check(&ctx, &env, &token, candidate);
            }
        }
        UpdateKind::CallbackQuery(query) => {
            if let Err(e) = handle_callback(&bot, &query, &questions, &env).await {
                console_error!("handle_callback error: {:?}", e);
                return Response::error("Update processing failed", 503);
            }
        }
        _ => {
            console_log!("Other update kind — ignored");
        }
    }

    Response::ok("OK")
}

/// Handle text messages: commands or plain echo.
async fn handle_text(
    bot: &Client<Executor>,
    chat_id: i64,
    text: &str,
    from_id: Option<i64>,
    env: &Env,
    questions: &[QuestionItem],
    bot_username: &str,
) -> Result<()> {
    if text.starts_with('/') {
        let parts: Vec<&str> = text.split_whitespace().collect();
        // Strip the `@botname` suffix so group commands like `/chatid@SphinxBot` match.
        let cmd = parts[0].split('@').next().unwrap_or(parts[0]);
        match cmd {
            "/start" => {
                let payload = parts.get(1).copied();
                handle_start(bot, chat_id, env, payload, questions, bot_username).await?;
            }
            "/help" => {
                send_message(bot, env, SendMessage {
                        chat_id,
                        text: "🤖 Sphinx Bot\n\n组内验证流程：\n• 加入群组后，点击验证按钮\n• 在 80 秒内连续回答 8 道题（答对 ≥ 6 题通过）\n\n命令：\n/start — 开始\n/help — 帮助\n/chatid — 获取当前群组 ID\n/status — 查看验证状态"
                            .to_string(),
                        parse_mode: None,
                        entities: None,
                        reply_parameters: None,
                        reply_markup: None,
                    })
                    .await?;
            }
            "/verify" => handle_verify(bot, chat_id, env, bot_username).await?,
            "/chatid" => handle_chatid(bot, chat_id, env).await?,
            "/status" => handle_status(bot, chat_id, env).await?,
            "/unban" => {
                if chat_id > 0 {
                    send_message(
                        bot,
                        env,
                        SendMessage {
                            chat_id,
                            text: "❌ 请在群组内使用此命令。".to_string(),
                            parse_mode: None,
                            entities: None,
                            reply_parameters: None,
                            reply_markup: None,
                        },
                    )
                    .await?;
                    return Ok(());
                }

                let sender_id = match from_id {
                    Some(id) => id,
                    None => return Ok(()),
                };

                let is_admin = match bot
                    .execute(GetChatMember {
                        chat_id,
                        user_id: sender_id,
                    })
                    .await
                {
                    Ok(member) => {
                        let status = member.get("status").and_then(|s| s.as_str()).unwrap_or("");
                        status == "administrator" || status == "creator"
                    }
                    Err(_) => false,
                };

                if !is_admin {
                    send_message(
                        bot,
                        env,
                        SendMessage {
                            chat_id,
                            text: "❌ 只有管理员可以使用此命令。".to_string(),
                            parse_mode: None,
                            entities: None,
                            reply_parameters: None,
                            reply_markup: None,
                        },
                    )
                    .await?;
                    return Ok(());
                }

                if let Some(target_id) = parts.get(1).and_then(|s| s.parse::<i64>().ok()) {
                    bot.execute(UnbanChatMember {
                        chat_id,
                        user_id: target_id,
                        only_if_banned: Some(true),
                    })
                    .await?;
                    send_message(
                        bot,
                        env,
                        SendMessage {
                            chat_id,
                            text: format!(
                                "✅ 已解除对用户 {} 的封禁。他们现在可以重新加入群组。",
                                target_id
                            ),
                            parse_mode: None,
                            entities: None,
                            reply_parameters: None,
                            reply_markup: None,
                        },
                    )
                    .await?;
                } else {
                    send_message(
                        bot,
                        env,
                        SendMessage {
                            chat_id,
                            text: "⚠️ 请提供要解封的用户 ID，例如：/unban 123456789".to_string(),
                            parse_mode: None,
                            entities: None,
                            reply_parameters: None,
                            reply_markup: None,
                        },
                    )
                    .await?;
                }
            }
            _ => {
                send_message(
                    bot,
                    env,
                    SendMessage {
                        chat_id,
                        text: format!("未知命令：{}\n发送 /help 查看可用命令", parts[0]),
                        parse_mode: None,
                        entities: None,
                        reply_parameters: None,
                        reply_markup: None,
                    },
                )
                .await?;
            }
        }
        return Ok(());
    }
    Ok(())
}

/// AuthHub helpers.
async fn auth_stub(env: &Env) -> anyhow::Result<Stub> {
    Ok(env
        .durable_object("AUTH_HUB")?
        .id_from_name("global")?
        .get_stub()?)
}

async fn auth_add_pending(env: &Env, user_id: i64, group_id: i64) -> anyhow::Result<()> {
    let stub = auth_stub(env).await?;
    let url = format!(
        "https://do/add_pending?user_id={}&group_id={}",
        user_id, group_id
    );
    let req = Request::new(&url, Method::Post)?;
    let response = stub.fetch_with_request(req).await?;
    if !(200..300).contains(&response.status_code()) {
        anyhow::bail!(
            "pending-state registration returned HTTP {}",
            response.status_code()
        );
    }
    Ok(())
}

pub(crate) async fn auth_remove_pending(
    env: &Env,
    user_id: i64,
    group_id: i64,
) -> anyhow::Result<()> {
    let stub = auth_stub(env).await?;
    let url = format!(
        "https://do/remove_pending?user_id={}&group_id={}",
        user_id, group_id
    );
    let req = Request::new(&url, Method::Post)?;
    let response = stub.fetch_with_request(req).await?;
    if !(200..300).contains(&response.status_code()) {
        anyhow::bail!(
            "pending-state removal returned HTTP {}",
            response.status_code()
        );
    }
    Ok(())
}

async fn auth_get_pending(env: &Env, user_id: i64) -> anyhow::Result<Vec<i64>> {
    let stub = auth_stub(env).await?;
    let url = format!("https://do/get_pending?user_id={}", user_id);
    let req = Request::new(&url, Method::Get)?;
    let mut resp = stub.fetch_with_request(req).await?;
    let text = resp.text().await?;
    Ok(serde_json::from_str(&text)?)
}

/// Route all membership mutations through the user's Durable Object owner.
pub(crate) async fn user_watch_stub(env: &Env, chat_id: i64, user_id: i64) -> Result<Stub> {
    Ok(env
        .durable_object("USER_WATCH_DO")?
        .id_from_name(&format!("watch_{}_{}", chat_id, user_id))?
        .get_stub()?)
}

async fn resolve_user_watch(
    env: &Env,
    chat_id: i64,
    user_id: i64,
    correct: bool,
) -> Result<durable::Resolution> {
    let stub = user_watch_stub(env, chat_id, user_id).await?;
    let req = Request::new(
        &format!(
            "https://do/resolve?chat_id={}&user_id={}&correct={}",
            chat_id, user_id, correct
        ),
        Method::Post,
    )?;
    let mut response = stub.fetch_with_request(req).await?;
    if !(200..300).contains(&response.status_code()) {
        anyhow::bail!(
            "verification owner returned HTTP {}",
            response.status_code()
        );
    }
    Ok(response.json().await?)
}

async fn start_user_quiz(
    env: &Env,
    chat_id: i64,
    user_id: i64,
    bank_len: usize,
) -> Result<durable::StartQuizOutcome> {
    let payload = durable::StartQuizRequest {
        chat_id,
        user_id,
        bank_len,
    };
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_body(Some(serde_json::to_string(&payload)?.into()));
    let request = Request::new_with_init("https://do/start_quiz", &init)?;
    let mut response = user_watch_stub(env, chat_id, user_id)
        .await?
        .fetch_with_request(request)
        .await?;
    if !(200..300).contains(&response.status_code()) {
        anyhow::bail!("quiz start owner returned HTTP {}", response.status_code());
    }
    Ok(response.json().await?)
}

async fn set_user_quiz_msg(
    env: &Env,
    chat_id: i64,
    user_id: i64,
    attempt: u32,
    message_id: u32,
) -> Result<()> {
    let payload = durable::SetQuizMsgRequest {
        chat_id,
        user_id,
        attempt,
        message_id,
    };
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_body(Some(serde_json::to_string(&payload)?.into()));
    let request = Request::new_with_init("https://do/set_quiz_msg", &init)?;
    let response = user_watch_stub(env, chat_id, user_id)
        .await?
        .fetch_with_request(request)
        .await?;
    if !(200..300).contains(&response.status_code()) {
        anyhow::bail!(
            "quiz message update returned HTTP {}",
            response.status_code()
        );
    }
    Ok(())
}

async fn submit_user_answer(
    env: &Env,
    payload: durable::AnswerRequest,
) -> Result<durable::AnswerOutcome> {
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_body(Some(serde_json::to_string(&payload)?.into()));
    let request = Request::new_with_init("https://do/answer", &init)?;
    let mut response = user_watch_stub(env, payload.chat_id, payload.user_id)
        .await?
        .fetch_with_request(request)
        .await?;
    if !(200..300).contains(&response.status_code()) {
        anyhow::bail!("quiz answer owner returned HTTP {}", response.status_code());
    }
    Ok(response.json().await?)
}

fn build_question_keyboard(
    group_id: i64,
    attempt: u32,
    step: usize,
    q_idx: usize,
    q: &QuestionItem,
) -> ReplyMarkup {
    let mut buttons: Vec<Vec<InlineKeyboardButton>> = Vec::new();
    for (i, opt) in q.options.iter().enumerate() {
        buttons.push(vec![InlineKeyboardButton {
            text: opt.clone(),
            kind: InlineKeyboardButtonKind::CallbackData {
                callback_data: quiz::format_answer_callback(group_id, attempt, step, q_idx, i),
            },
        }]);
    }
    ReplyMarkup::InlineKeyboard {
        inline_keyboard: buttons,
    }
}

async fn edit_or_send_quiz_message<F>(
    bot: &Client<Executor>,
    env: &Env,
    chat_id: i64,
    target_message_id: Option<u32>,
    text: String,
    make_markup: F,
) -> Result<u32>
where
    F: Fn() -> Option<ReplyMarkup>,
{
    if let Some(message_id) = target_message_id
        && bot
            .execute(EditMessageText {
                chat_id,
                message_id,
                text: text.clone(),
                parse_mode: None,
                reply_markup: make_markup(),
            })
            .await
            .is_ok()
    {
        return Ok(message_id);
    }
    let sent = send_message(
        bot,
        env,
        SendMessage {
            chat_id,
            text,
            parse_mode: None,
            entities: None,
            reply_parameters: None,
            reply_markup: make_markup(),
        },
    )
    .await?;
    Ok(sent.id)
}

/// The service-message ID identifies an admission attempt. Redelivering an old
/// update must not re-restrict a verified user or restart a newer attempt.
async fn handle_service_msg(
    chat_id: i64,
    join_id: u32,
    raw: &Value,
    monitored: &HashSet<i64>,
    bot_username: &str,
    env: &Env,
) -> Result<()> {
    if !monitored.contains(&chat_id) {
        return Ok(());
    }
    let Some(new_members) = raw.get("new_chat_members").and_then(|v| v.as_array()) else {
        return Ok(());
    };
    for member in new_members {
        register_join(chat_id, join_id, None, member, bot_username, env).await?;
    }
    Ok(())
}

async fn register_join(
    chat_id: i64,
    join_id: u32,
    membership_join: Option<durable::MembershipJoin>,
    member: &Value,
    bot_username: &str,
    env: &Env,
) -> Result<()> {
    let Some(user_id) = member.get("id").and_then(Value::as_i64) else {
        return Ok(());
    };
    if member.get("is_bot").and_then(Value::as_bool) == Some(true) {
        return Ok(());
    }
    let display_name = match member.get("username").and_then(Value::as_str) {
        Some(username) if !username.is_empty() => format!("@{username}"),
        _ => member
            .get("first_name")
            .and_then(Value::as_str)
            .unwrap_or("User")
            .to_string(),
    };
    let join = durable::JoinRequest {
        chat_id,
        user_id,
        join_id,
        membership_join,
        display_name,
        bot_username: bot_username.to_string(),
    };
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_body(Some(serde_json::to_string(&join)?.into()));
    let request = Request::new_with_init("https://do/join", &init)?;
    let response = user_watch_stub(env, chat_id, user_id)
        .await?
        .fetch_with_request(request)
        .await?;
    if !(200..300).contains(&response.status_code()) {
        anyhow::bail!(
            "registration owner returned HTTP {}",
            response.status_code()
        );
    }
    Ok(())
}

/// Verify a user in a group — unrestrict and clear tag.
async fn verify_user(bot: &Client<Executor>, group_id: i64, user_id: i64) -> Result<()> {
    bot.execute(RestrictChatMember {
        chat_id: group_id,
        user_id,
        // Telegram requires every permission to be true to lift the individual
        // restriction; the user then follows the group's default permissions.
        permissions: ChatPermissions::all(true),
        until_date: None,
        use_independent_chat_permissions: None,
    })
    .await?;

    bot.execute(SetChatMemberTag {
        chat_id: group_id,
        user_id,
        tag: Some(String::new()),
    })
    .await?;
    Ok(())
}

/// Handle inline button clicks (callback queries).
async fn handle_callback(
    bot: &Client<Executor>,
    query: &turingram::types::CallbackQuery,
    questions: &[QuestionItem],
    env: &Env,
) -> Result<()> {
    let data = match &query.data {
        Some(d) => d,
        None => return Ok(()),
    };

    let parts: Vec<&str> = data.split(':').collect();
    if parts.len() < 2 || (parts[0] != "answer" && parts[0] != "unban") {
        return Ok(());
    }

    let user_id = query.from.id;

    //
    // answer:{group_id}:{attempt}:{step}:{q_idx}:{opt_idx} — answer to verification question
    //
    if parts[0] == "answer" {
        let Some(parsed) = quiz::parse_answer_callback(data) else {
            return Ok(());
        };
        let (group_id, attempt, step, q_idx, opt_idx) = match parsed {
            quiz::ParsedAnswerCallback::Quiz {
                group_id,
                attempt,
                step,
                q_idx,
                opt_idx,
            } => (group_id, attempt, step, q_idx, opt_idx),
            quiz::ParsedAnswerCallback::Legacy { .. } => {
                if let Some(msg) = &query.message {
                    let _ = bot
                        .execute(EditMessageReplyMarkup {
                            chat_id: msg.chat.id,
                            message_id: msg.id,
                            reply_markup: None,
                        })
                        .await;
                }
                bot.execute(AnswerCallbackQuery {
                    callback_query_id: query.id.clone(),
                    text: Some(
                        "⚠️ 验证规则已更新，请重新点击群内验证按钮或发送 /start 获取新题目。"
                            .to_string(),
                    ),
                    show_alert: true,
                })
                .await?;
                return Ok(());
            }
        };

        let Some(q) = questions.get(q_idx) else {
            return Ok(());
        };
        if opt_idx >= q.options.len() {
            return Ok(());
        }

        let outcome = submit_user_answer(
            env,
            durable::AnswerRequest {
                chat_id: group_id,
                user_id,
                attempt,
                step,
                q_idx,
                opt_idx,
                correct: q.correct.contains(&opt_idx),
            },
        )
        .await?;

        let target_chat_id = query
            .message
            .as_ref()
            .map(|msg| msg.chat.id)
            .unwrap_or(user_id);
        let target_msg_id = query.message.as_ref().map(|msg| msg.id);

        match outcome {
            durable::AnswerOutcome::NextQuestion {
                attempt,
                step: next_step,
                total,
                pass_threshold,
                next_q_idx,
                deadline_ms,
                ..
            } => {
                bot.execute(AnswerCallbackQuery {
                    callback_query_id: query.id.clone(),
                    text: Some(format!("已提交第 {}/{} 题，请继续下一题", next_step, total)),
                    show_alert: false,
                })
                .await?;

                if let Some(next_q) = questions.get(next_q_idx) {
                    let remaining_secs =
                        quiz::remaining_seconds(deadline_ms, Date::now().as_millis());
                    let text = quiz::format_question_text(
                        next_step,
                        total,
                        pass_threshold,
                        remaining_secs,
                        &next_q.text,
                    );
                    let updated_msg_id = edit_or_send_quiz_message(
                        bot,
                        env,
                        target_chat_id,
                        target_msg_id,
                        text,
                        || {
                            Some(build_question_keyboard(
                                group_id, attempt, next_step, next_q_idx, next_q,
                            ))
                        },
                    )
                    .await?;
                    if target_msg_id != Some(updated_msg_id) {
                        let _ =
                            set_user_quiz_msg(env, group_id, user_id, attempt, updated_msg_id)
                                .await;
                    }
                }
            }
            durable::AnswerOutcome::Verified {
                correct_count,
                total,
                pass_threshold,
            } => {
                bot.execute(AnswerCallbackQuery {
                    callback_query_id: query.id.clone(),
                    text: Some(format!(
                        "✅ 验证通过（答对 {}/{} 题）！欢迎入群！",
                        correct_count, total
                    )),
                    show_alert: true,
                })
                .await?;
                let text = format!(
                    "✅ 验证通过！共答对 {}/{} 题（通过门槛 ≥ {} 题）。\n你的限制已被解除，欢迎加入群组！\n\nVerification passed ({}/{}). You are now verified and unrestricted.",
                    correct_count, total, pass_threshold, correct_count, total
                );
                let _ = edit_or_send_quiz_message(
                    bot,
                    env,
                    target_chat_id,
                    target_msg_id,
                    text,
                    || None,
                )
                .await?;
            }
            durable::AnswerOutcome::Banned {
                correct_count,
                total,
                pass_threshold,
            } => {
                bot.execute(AnswerCallbackQuery {
                    callback_query_id: query.id.clone(),
                    text: Some(format!(
                        "❌ 验证未通过（答对 {}/{} 题），你已被移出群组，一周后可重新验证。",
                        correct_count, total
                    )),
                    show_alert: true,
                })
                .await?;
                let text = format!(
                    "❌ 验证未通过：共答对 {}/{} 题（需至少答对 {} 题）。\n你已被移出群组，一周后可重新加入验证。\n\nVerification failed ({}/{}, required ≥ {}). You were removed from the group and can rejoin in one week.",
                    correct_count, total, pass_threshold, correct_count, total, pass_threshold
                );
                let _ = edit_or_send_quiz_message(
                    bot,
                    env,
                    target_chat_id,
                    target_msg_id,
                    text,
                    || None,
                )
                .await?;

                let unban_btn = InlineKeyboardButton {
                    text: format!("🔓 解封用户 {}", user_id),
                    kind: InlineKeyboardButtonKind::CallbackData {
                        callback_data: format!("unban:{}:{}", group_id, user_id),
                    },
                };
                send_message(
                    bot,
                    env,
                    SendMessage {
                        chat_id: group_id,
                        text: format!(
                            "❌ 用户 <a href=\"tg://user?id={}\">{}</a> 验证未通过（答对 {}/{} 题，需 ≥ {} 题），已被移出群组并封禁一周。",
                            user_id, user_id, correct_count, total, pass_threshold
                        ),
                        parse_mode: Some(ParseMode::Html),
                        entities: None,
                        reply_parameters: None,
                        reply_markup: Some(ReplyMarkup::InlineKeyboard {
                            inline_keyboard: vec![vec![unban_btn]],
                        }),
                    },
                )
                .await?;
            }
            durable::AnswerOutcome::TimedOut => {
                let timeout_secs = quiz::VERIFICATION_TIMEOUT_MS / 1000;
                bot.execute(AnswerCallbackQuery {
                    callback_query_id: query.id.clone(),
                    text: Some(format!(
                        "⏱ 验证已超时（超过 {} 秒），你已被移出群组。",
                        timeout_secs
                    )),
                    show_alert: true,
                })
                .await?;
                let text = format!(
                    "⏱ 验证超时（已超过 {} 秒总时限），验证失败。\n你已被移出群组，一周后可重新加入验证。\n\nVerification timed out ({}s limit). You were removed from the group and can rejoin in one week.",
                    timeout_secs, timeout_secs
                );
                let _ = edit_or_send_quiz_message(
                    bot,
                    env,
                    target_chat_id,
                    target_msg_id,
                    text,
                    || None,
                )
                .await?;

                let unban_btn = InlineKeyboardButton {
                    text: format!("🔓 解封用户 {}", user_id),
                    kind: InlineKeyboardButtonKind::CallbackData {
                        callback_data: format!("unban:{}:{}", group_id, user_id),
                    },
                };
                send_message(
                    bot,
                    env,
                    SendMessage {
                        chat_id: group_id,
                        text: format!(
                            "⏱ 用户 <a href=\"tg://user?id={}\">{}</a> 验证超时（超过 {} 秒），已被移出群组并封禁一周。",
                            user_id, user_id, timeout_secs
                        ),
                        parse_mode: Some(ParseMode::Html),
                        entities: None,
                        reply_parameters: None,
                        reply_markup: Some(ReplyMarkup::InlineKeyboard {
                            inline_keyboard: vec![vec![unban_btn]],
                        }),
                    },
                )
                .await?;
            }
            durable::AnswerOutcome::StaleStep {
                current_step,
                total,
                current_quiz_msg_id,
            } => {
                // Only clear markup if the click came from an older message; never
                // strip the active message that a winning concurrent click edited.
                if let Some(msg) = &query.message
                    && current_quiz_msg_id != Some(msg.id)
                {
                    let _ = bot
                        .execute(EditMessageReplyMarkup {
                            chat_id: msg.chat.id,
                            message_id: msg.id,
                            reply_markup: None,
                        })
                        .await;
                }
                let hint = if current_step < total {
                    format!(
                        "⚠️ 该题已提交或已过期，请继续作答第 {}/{} 题。",
                        current_step + 1,
                        total
                    )
                } else {
                    "⚠️ 该题已提交，请稍候查看结果。".to_string()
                };
                bot.execute(AnswerCallbackQuery {
                    callback_query_id: query.id.clone(),
                    text: Some(hint),
                    show_alert: false,
                })
                .await?;
            }
            durable::AnswerOutcome::AlreadyResolved => {
                if let Some(msg) = &query.message {
                    let _ = bot
                        .execute(EditMessageReplyMarkup {
                            chat_id: msg.chat.id,
                            message_id: msg.id,
                            reply_markup: None,
                        })
                        .await;
                }
                bot.execute(AnswerCallbackQuery {
                    callback_query_id: query.id.clone(),
                    text: Some("⚠️ 该验证已失效或你无需验证。".to_string()),
                    show_alert: true,
                })
                .await?;
            }
        }
        return Ok(());
    }

    let group_id: i64 = match parts[1].parse() {
        Ok(id) => id,
        Err(_) => return Ok(()),
    };

    //
    // unban:{group_id}:{target_id} — admin clicked unban button
    //
    if parts[0] == "unban" {
        if parts.len() != 3 {
            return Ok(());
        }
        let target_id: i64 = match parts[2].parse() {
            Ok(id) => id,
            Err(_) => return Ok(()),
        };

        let is_admin = match bot
            .execute(GetChatMember {
                chat_id: group_id,
                user_id,
            })
            .await
        {
            Ok(member) => {
                let status = member.get("status").and_then(|s| s.as_str()).unwrap_or("");
                status == "administrator" || status == "creator"
            }
            Err(_) => false,
        };

        if !is_admin {
            bot.execute(AnswerCallbackQuery {
                callback_query_id: query.id.clone(),
                text: Some("❌ 只有管理员可以执行此操作。".to_string()),
                show_alert: true,
            })
            .await?;
            return Ok(());
        }

        bot.execute(UnbanChatMember {
            chat_id: group_id,
            user_id: target_id,
            only_if_banned: Some(true),
        })
        .await?;

        bot.execute(AnswerCallbackQuery {
            callback_query_id: query.id.clone(),
            text: Some(format!("✅ 已解除对用户 {} 的封禁。", target_id)),
            show_alert: true,
        })
        .await?;

        send_message(
            bot,
            env,
            SendMessage {
                chat_id: group_id,
                text: format!(
                    "✅ 管理员已解除对用户 <a href=\"tg://user?id={}\">{}</a> 的封禁。",
                    target_id, target_id
                ),
                parse_mode: Some(ParseMode::Html),
                entities: None,
                reply_parameters: None,
                reply_markup: None,
            },
        )
        .await?;

        return Ok(());
    }

    Ok(())
}

/// /start in private chat — initiate user session or verify via deep-link.
async fn handle_start(
    bot: &Client<Executor>,
    chat_id: i64,
    env: &Env,
    payload: Option<&str>,
    questions: &[QuestionItem],
    bot_username: &str,
) -> Result<()> {
    // Handle deep-link verification: /start verify_{group_id}
    if let Some(payload) = payload
        && let Some(group_id_str) = payload.strip_prefix("verify_")
        && let Ok(group_id) = group_id_str.parse::<i64>()
    {
        // Check membership and tag via Telegram API instead of KV
        let mut needs_verify = false;
        let mut is_member = false;

        if let Ok(v) = bot
            .execute(GetChatMember {
                chat_id: group_id,
                user_id: chat_id,
            })
            .await
        {
            let status = v.get("status").and_then(|s| s.as_str()).unwrap_or("");
            is_member = status != "left" && status != "kicked";

            let tag = v.get("tag").and_then(|t| t.as_str()).unwrap_or("");
            needs_verify = tag == "suspending";
        }

        if !is_member {
            send_message(
                bot,
                env,
                SendMessage {
                    chat_id,
                    text: "⏳ 没有待处理的验证请求。\n\n请先加入群组，然后重新点击验证按钮。"
                        .to_string(),
                    parse_mode: None,
                    entities: None,
                    reply_parameters: None,
                    reply_markup: None,
                },
            )
            .await?;
            return Ok(());
        }

        if !needs_verify {
            send_message(bot, env, SendMessage {
                            chat_id,
                            text: "✅ 你已完成验证或无需验证。\n\nYou do not need verification or have already been verified."
                                .to_string(),
                            parse_mode: None,
                            entities: None,
                            reply_parameters: None,
                            reply_markup: None,
                        })
                        .await?;
            return Ok(());
        }

        if questions.is_empty() {
            // Even an empty question bank must use the same serialized owner.
            if resolve_user_watch(env, group_id, chat_id, true).await?
                != durable::Resolution::Verified
            {
                return Ok(());
            }
            send_message(bot, env, SendMessage {
                            chat_id,
                            text: "✅ 验证成功！你已在群组中完成身份验证。\n\nVerification successful! You are now verified in the group."
                                .to_string(),
                            parse_mode: None,
                            entities: None,
                            reply_parameters: None,
                            reply_markup: None,
                        })
                        .await?;
            return Ok(());
        }

        match start_user_quiz(env, group_id, chat_id, questions.len()).await? {
            durable::StartQuizOutcome::Active {
                attempt,
                step,
                total,
                pass_threshold,
                q_idx,
                deadline_ms,
                previous_msg_id,
                ..
            } => {
                if let Some(old_msg_id) = previous_msg_id {
                    let _ = bot
                        .execute(EditMessageReplyMarkup {
                            chat_id,
                            message_id: old_msg_id,
                            reply_markup: None,
                        })
                        .await;
                }
                if let Some(q) = questions.get(q_idx) {
                    let remaining_secs =
                        quiz::remaining_seconds(deadline_ms, Date::now().as_millis());
                    let text = quiz::format_question_text(
                        step,
                        total,
                        pass_threshold,
                        remaining_secs,
                        &q.text,
                    );
                    let sent = send_message(
                        bot,
                        env,
                        SendMessage {
                            chat_id,
                            text,
                            parse_mode: None,
                            entities: None,
                            reply_parameters: None,
                            reply_markup: Some(build_question_keyboard(
                                group_id, attempt, step, q_idx, q,
                            )),
                        },
                    )
                    .await?;
                    let _ = set_user_quiz_msg(env, group_id, chat_id, attempt, sent.id).await;
                }
            }
            durable::StartQuizOutcome::TimedOut => {
                let timeout_secs = quiz::VERIFICATION_TIMEOUT_MS / 1000;
                send_message(
                    bot,
                    env,
                    SendMessage {
                        chat_id,
                        text: format!(
                            "⏱ 验证已超时（超过 {} 秒），你已被移出群组，一周后可重新加入验证。\n\nVerification timed out ({}s limit). You were removed from the group.",
                            timeout_secs, timeout_secs
                        ),
                        parse_mode: None,
                        entities: None,
                        reply_parameters: None,
                        reply_markup: None,
                    },
                )
                .await?;
            }
            durable::StartQuizOutcome::NotPending => {
                send_message(
                    bot,
                    env,
                    SendMessage {
                        chat_id,
                        text: "✅ 你已完成验证或无需验证。\n\nYou do not need verification or have already been verified."
                            .to_string(),
                        parse_mode: None,
                        entities: None,
                        reply_parameters: None,
                        reply_markup: None,
                    },
                )
                .await?;
            }
        }
        return Ok(());
    }

    // Check for pending verifications via AuthHub
    let pending_groups = auth_get_pending(env, chat_id).await.unwrap_or_default();

    if pending_groups.is_empty() {
        send_message(bot, env, SendMessage {
                chat_id,
                text: "👋 你好！我是 Sphinx Bot。\n\n如果你刚刚加入了某个受监控的群组，请点击群组内的验证按钮，然后在此私聊中完成验证。\n\n发送 /help 查看帮助。"
                    .to_string(),
                parse_mode: None,
                entities: None,
                reply_parameters: None,
                reply_markup: None,
            })
            .await?;
        return Ok(());
    }

    // Build verification buttons for each pending group
    let mut buttons: Vec<Vec<InlineKeyboardButton>> = Vec::new();
    for &gid in &pending_groups {
        buttons.push(vec![InlineKeyboardButton {
            text: format!("✅ 验证群组 {}", gid),
            kind: InlineKeyboardButtonKind::Url {
                url: format!("https://t.me/{}?start=verify_{}", bot_username, gid),
            },
        }]);
    }

    let markup = ReplyMarkup::InlineKeyboard {
        inline_keyboard: buttons,
    };

    send_message(
        bot,
        env,
        SendMessage {
            chat_id,
            text: "👋 你好！检测到你有待验证的请求，请选择要验证的群组：".to_string(),
            parse_mode: None,
            entities: None,
            reply_parameters: None,
            reply_markup: Some(markup),
        },
    )
    .await?;
    Ok(())
}

/// /chatid — get current chat ID.
async fn handle_chatid(bot: &Client<Executor>, chat_id: i64, env: &Env) -> Result<()> {
    let text = if chat_id < 0 {
        format!(
            "📋 当前群组 ID：{}\n\n提示：该 ID 可用于 MONITORED_GROUPS 配置。",
            chat_id
        )
    } else {
        format!("📋 当前会话 ID：{}", chat_id)
    };
    send_message(
        bot,
        env,
        SendMessage {
            chat_id,
            text,
            parse_mode: None,
            entities: None,
            reply_parameters: None,
            reply_markup: None,
        },
    )
    .await?;
    Ok(())
}

/// /verify in private chat — check if user has pending verification.
async fn handle_verify(
    bot: &Client<Executor>,
    chat_id: i64,
    env: &Env,
    bot_username: &str,
) -> Result<()> {
    // Check pending verifications via AuthHub
    let pending_groups = auth_get_pending(env, chat_id).await.unwrap_or_default();

    if pending_groups.is_empty() {
        send_message(
            bot,
            env,
            SendMessage {
                chat_id,
                text: "📭 没有待处理的验证请求。\n\n如果你刚加入群组，请点击群组内的验证按钮。"
                    .to_string(),
                parse_mode: None,
                entities: None,
                reply_parameters: None,
                reply_markup: None,
            },
        )
        .await?;
        return Ok(());
    }

    let mut buttons: Vec<Vec<InlineKeyboardButton>> = Vec::new();
    for &group_id in &pending_groups {
        buttons.push(vec![InlineKeyboardButton {
            text: format!("✅ 去验证群组 {}", group_id),
            kind: InlineKeyboardButtonKind::Url {
                url: format!("https://t.me/{}?start=verify_{}", bot_username, group_id),
            },
        }]);
    }

    send_message(
        bot,
        env,
        SendMessage {
            chat_id,
            text: "你有待处理的验证请求，请点击下方按钮进行验证：".to_string(),
            parse_mode: None,
            entities: None,
            reply_parameters: None,
            reply_markup: Some(ReplyMarkup::InlineKeyboard {
                inline_keyboard: buttons,
            }),
        },
    )
    .await?;
    Ok(())
}

/// /status in private chat — check verification status.
async fn handle_status(bot: &Client<Executor>, chat_id: i64, env: &Env) -> Result<()> {
    // Fetch pending groups via AuthHub
    let pending_groups = auth_get_pending(env, chat_id).await.unwrap_or_default();

    if pending_groups.is_empty() {
        send_message(
            bot,
            env,
            SendMessage {
                chat_id,
                text: "📭 没有相关验证记录。".to_string(),
                parse_mode: None,
                entities: None,
                reply_parameters: None,
                reply_markup: None,
            },
        )
        .await?;
        return Ok(());
    }

    let mut lines = vec!["📋 你的验证状态：".to_string()];
    for &gid in &pending_groups {
        lines.push(format!("  • 群组 {} → ⏳ 待验证", gid));
    }

    send_message(
        bot,
        env,
        SendMessage {
            chat_id,
            text: lines.join("\n"),
            parse_mode: None,
            entities: None,
            reply_parameters: None,
            reply_markup: None,
        },
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_question_bank_is_valid_and_supports_8_question_quiz() {
        let questions = load_questions();
        assert!(
            questions.len() >= quiz::QUIZ_QUESTION_COUNT,
            "expected at least {} questions in config.toml, got {}",
            quiz::QUIZ_QUESTION_COUNT,
            questions.len()
        );
        for (i, q) in questions.iter().enumerate() {
            assert!(!q.text.trim().is_empty(), "question {i} has empty text");
            assert!(
                q.options.len() >= 2,
                "question {i} should have at least 2 options"
            );
            assert!(
                !q.correct.is_empty(),
                "question {i} must have at least one correct option"
            );
            for &idx in &q.correct {
                assert!(
                    idx < q.options.len(),
                    "question {i} correct index {idx} out of bounds for {} options",
                    q.options.len()
                );
            }
        }
    }

    #[test]
    fn webhook_update_and_spam_candidate_extraction_cover_text_caption_and_edits() {
        let monitored: HashSet<i64> = [-1001].into_iter().collect();

        // Group text message
        let msg_update: WebhookUpdate = serde_json::from_str(
            r#"{"update_id":1,"message":{"message_id":10,"date":1,"chat":{"id":-1001,"type":"supergroup"},"from":{"id":42,"is_bot":false,"first_name":"Alice"},"text":"买币加微信"}}"#,
        )
        .expect("parse text message");
        let UpdateKind::Message(msg) = msg_update.update.kind else {
            panic!("expected message");
        };
        let c = extract_spam_candidate(&msg, &monitored, false).expect("candidate");
        assert_eq!(c.source, spam::SpamMessageSource::MessageText);
        assert_eq!(c.text, "买币加微信");
        assert_eq!(c.message_id, 10);

        // Group photo with caption
        let cap_update: WebhookUpdate = serde_json::from_str(
            r#"{"update_id":2,"message":{"message_id":11,"date":1,"chat":{"id":-1001,"type":"supergroup"},"from":{"id":42,"is_bot":false,"first_name":"Alice"},"photo":[{"file_id":"x"}],"caption":"点击领福利"}}"#,
        )
        .expect("parse caption message");
        let UpdateKind::Message(cap_msg) = cap_update.update.kind else {
            panic!("expected message");
        };
        let c = extract_spam_candidate(&cap_msg, &monitored, false).expect("caption candidate");
        assert_eq!(c.source, spam::SpamMessageSource::MessageCaption);
        assert_eq!(c.text, "点击领福利");

        // Edited text message
        let edit_update: WebhookUpdate = serde_json::from_str(
            r#"{"update_id":3,"edited_message":{"message_id":10,"date":1,"edit_date":2,"chat":{"id":-1001,"type":"supergroup"},"from":{"id":42,"is_bot":false,"first_name":"Alice"},"text":"编辑后的广告"}}"#,
        )
        .expect("parse edited message");
        let edited = edit_update.edited_message.expect("edited_message");
        let c = extract_spam_candidate(&edited, &monitored, true).expect("edit candidate");
        assert_eq!(c.source, spam::SpamMessageSource::EditedText);
        assert_eq!(c.text, "编辑后的广告");

        // Edited caption message
        let edit_cap_update: WebhookUpdate = serde_json::from_str(
            r#"{"update_id":4,"edited_message":{"message_id":11,"date":1,"edit_date":3,"chat":{"id":-1001,"type":"supergroup"},"from":{"id":42,"is_bot":false,"first_name":"Alice"},"photo":[{"file_id":"x"}],"caption":"编辑后的广告图"}}"#,
        )
        .expect("parse edited caption");
        let edited_cap = edit_cap_update.edited_message.expect("edited_message");
        let c = extract_spam_candidate(&edited_cap, &monitored, true).expect("edit cap candidate");
        assert_eq!(c.source, spam::SpamMessageSource::EditedCaption);
        assert_eq!(c.text, "编辑后的广告图");

        // Pure emoji, stickers, commands, bots, and unmonitored chats are skipped
        let skip_payloads = [
            r#"{"update_id":5,"message":{"message_id":12,"date":1,"chat":{"id":-1001,"type":"supergroup"},"from":{"id":42,"is_bot":false,"first_name":"Alice"},"text":"👍👍😂"}}"#,
            r#"{"update_id":6,"message":{"message_id":13,"date":1,"chat":{"id":-1001,"type":"supergroup"},"from":{"id":42,"is_bot":false,"first_name":"Alice"},"sticker":{"file_id":"s"}}}"#,
            r#"{"update_id":7,"message":{"message_id":14,"date":1,"chat":{"id":-1001,"type":"supergroup"},"from":{"id":42,"is_bot":false,"first_name":"Alice"},"text":"/help"}}"#,
            r#"{"update_id":8,"message":{"message_id":15,"date":1,"chat":{"id":-1001,"type":"supergroup"},"from":{"id":42,"is_bot":true,"first_name":"Bot"},"text":"bot ad"}}"#,
            r#"{"update_id":9,"message":{"message_id":16,"date":1,"chat":{"id":-9999,"type":"supergroup"},"from":{"id":42,"is_bot":false,"first_name":"Alice"},"text":"other group"}}"#,
        ];
        for payload in skip_payloads {
            let u: WebhookUpdate = serde_json::from_str(payload).expect("parse skip");
            let UpdateKind::Message(m) = u.update.kind else {
                panic!("expected message");
            };
            assert!(
                extract_spam_candidate(&m, &monitored, false).is_none(),
                "expected None for {payload}"
            );
        }
    }
}
