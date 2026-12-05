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

// Keep these alive for wasm-bindgen Durable Object exports
#[allow(unused_imports)]
use auth_hub::AuthHub;
#[allow(unused_imports)]
use durable::UserWatchDO;

use worker::*;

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

#[derive(Debug, Serialize)]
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

fn pick_question(questions: &[QuestionItem], user_id: i64) -> Option<(usize, &QuestionItem)> {
    if questions.is_empty() {
        return None;
    }
    let idx = (user_id as usize).wrapping_add(Date::now().as_millis() as usize) % questions.len();
    Some((idx, &questions[idx]))
}

#[derive(Deserialize)]
struct WebhookUpdate {
    chat_member: Option<ChatMemberUpdate>,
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

#[event(fetch)]
pub async fn main(req: Request, env: Env, _ctx: worker::Context) -> worker::Result<Response> {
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

    match update.update.kind {
        UpdateKind::Message(msg) => {
            let chat_id = msg.chat.id;
            let from_id = msg.from.as_ref().map(|u| u.id);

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
                bot.execute(SendMessage {
                        chat_id,
                        text: "🤖 Sphinx Bot\n\n组内验证流程：\n• 加入群组后，点击验证按钮\n• 私聊 bot 输入 /verify 完成验证\n\n命令：\n/start — 开始\n/help — 帮助\n/chatid — 获取当前群组 ID\n/status — 查看验证状态"
                            .to_string(),
                        parse_mode: None,
                        entities: None,
                        reply_parameters: None,
                        reply_markup: None,
                    })
                    .await?;
            }
            "/verify" => handle_verify(bot, chat_id, env, bot_username).await?,
            "/chatid" => handle_chatid(bot, chat_id).await?,
            "/status" => handle_status(bot, chat_id, env).await?,
            "/unban" => {
                if chat_id > 0 {
                    bot.execute(SendMessage {
                        chat_id,
                        text: "❌ 请在群组内使用此命令。".to_string(),
                        parse_mode: None,
                        entities: None,
                        reply_parameters: None,
                        reply_markup: None,
                    })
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
                    bot.execute(SendMessage {
                        chat_id,
                        text: "❌ 只有管理员可以使用此命令。".to_string(),
                        parse_mode: None,
                        entities: None,
                        reply_parameters: None,
                        reply_markup: None,
                    })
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
                    bot.execute(SendMessage {
                        chat_id,
                        text: format!(
                            "✅ 已解除对用户 {} 的封禁。他们现在可以重新加入群组。",
                            target_id
                        ),
                        parse_mode: None,
                        entities: None,
                        reply_parameters: None,
                        reply_markup: None,
                    })
                    .await?;
                } else {
                    bot.execute(SendMessage {
                        chat_id,
                        text: "⚠️ 请提供要解封的用户 ID，例如：/unban 123456789".to_string(),
                        parse_mode: None,
                        entities: None,
                        reply_parameters: None,
                        reply_markup: None,
                    })
                    .await?;
                }
            }
            _ => {
                bot.execute(SendMessage {
                    chat_id,
                    text: format!("未知命令：{}\n发送 /help 查看可用命令", parts[0]),
                    parse_mode: None,
                    entities: None,
                    reply_parameters: None,
                    reply_markup: None,
                })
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
async fn user_watch_stub(env: &Env, chat_id: i64, user_id: i64) -> Result<Stub> {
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
    // answer:{group_id}:{option_index} — answer to verification question
    //
    if parts[0] == "answer" {
        if parts.len() != 4 {
            return Ok(());
        }
        let group_id: i64 = match parts[1].parse() {
            Ok(id) => id,
            Err(_) => return Ok(()),
        };
        let q_idx: usize = match parts[2].parse() {
            Ok(i) => i,
            Err(_) => return Ok(()),
        };
        let opt_idx: usize = match parts[3].parse() {
            Ok(i) => i,
            Err(_) => return Ok(()),
        };

        let Some(q) = questions.get(q_idx) else {
            return Ok(());
        };
        if opt_idx >= q.options.len() {
            return Ok(());
        }
        let resolution =
            resolve_user_watch(env, group_id, user_id, q.correct.contains(&opt_idx)).await?;

        // Only consume the keyboard after the owner accepted the attempt.
        if let Some(msg) = &query.message {
            let _ = bot
                .execute(EditMessageReplyMarkup {
                    chat_id: msg.chat.id,
                    message_id: msg.id,
                    reply_markup: None,
                })
                .await;
        }
        if resolution == durable::Resolution::AlreadyResolved {
            bot.execute(AnswerCallbackQuery {
                callback_query_id: query.id.clone(),
                text: Some("⚠️ 该验证已失效或你无需验证。".to_string()),
                show_alert: true,
            })
            .await?;
            return Ok(());
        }

        if let Some(q) = questions.get(q_idx) {
            if q.correct.contains(&opt_idx) {
                bot.execute(AnswerCallbackQuery {
                    callback_query_id: query.id.clone(),
                    text: Some("✅ 回答正确！验证成功！".to_string()),
                    show_alert: true,
                })
                .await?;
                bot.execute(SendMessage {
                        chat_id: user_id,
                        text: "✅ 回答正确！你的限制已被解除，欢迎加入群组！\n\nCorrect answer! You are now verified and unrestricted."
                            .to_string(),
                        parse_mode: None,
                        entities: None,
                        reply_parameters: None,
                        reply_markup: None,
                    })
                    .await?;
            } else {
                bot.execute(AnswerCallbackQuery {
                    callback_query_id: query.id.clone(),
                    text: Some("❌ 回答错误，你已被移出群组，一周后可重新验证。".to_string()),
                    show_alert: true,
                })
                .await?;
                bot.execute(SendMessage {
                        chat_id: user_id,
                        text: "回答错误，你已被移出群组，一周后可重新加入验证。\n\nWrong answer. You were removed from the group. You can rejoin and retry in one week."
                            .to_string(),
                        parse_mode: None,
                        entities: None,
                        reply_parameters: None,
                        reply_markup: None,
                    })
                    .await?;

                // Notify group about the wrong answer, with an unban button
                let unban_btn = InlineKeyboardButton {
                    text: format!("🔓 解封用户 {}", user_id),
                    kind: InlineKeyboardButtonKind::CallbackData {
                        callback_data: format!("unban:{}:{}", group_id, user_id),
                    },
                };
                bot.execute(SendMessage {
                        chat_id: group_id,
                        text: format!(
                            "❌ 用户 <a href=\"tg://user?id={}\">{}</a> 验证回答错误，已被移出群组并封禁一周。",
                            user_id, user_id
                        ),
                        parse_mode: Some(ParseMode::Html),
                        entities: None,
                        reply_parameters: None,
                        reply_markup: Some(ReplyMarkup::InlineKeyboard {
                            inline_keyboard: vec![vec![unban_btn]],
                        }),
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

        bot.execute(SendMessage {
            chat_id: group_id,
            text: format!(
                "✅ 管理员已解除对用户 <a href=\"tg://user?id={}\">{}</a> 的封禁。",
                target_id, target_id
            ),
            parse_mode: Some(ParseMode::Html),
            entities: None,
            reply_parameters: None,
            reply_markup: None,
        })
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
            bot.execute(SendMessage {
                chat_id,
                text: "⏳ 没有待处理的验证请求。\n\n请先加入群组，然后重新点击验证按钮。"
                    .to_string(),
                parse_mode: None,
                entities: None,
                reply_parameters: None,
                reply_markup: None,
            })
            .await?;
            return Ok(());
        }

        if !needs_verify {
            bot.execute(SendMessage {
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

        if let Some((q_idx, q)) = pick_question(questions, chat_id) {
            // Send verification question
            let mut buttons: Vec<Vec<InlineKeyboardButton>> = Vec::new();
            for (i, opt) in q.options.iter().enumerate() {
                buttons.push(vec![InlineKeyboardButton {
                    text: opt.clone(),
                    kind: InlineKeyboardButtonKind::CallbackData {
                        callback_data: format!("answer:{}:{}:{}", group_id, q_idx, i),
                    },
                }]);
            }
            bot.execute(SendMessage {
                chat_id,
                text: format!(
                    "请回答以下问题以完成验证：\n\n{}\n\nPlease answer to complete verification:",
                    q.text
                ),
                parse_mode: None,
                entities: None,
                reply_parameters: None,
                reply_markup: Some(ReplyMarkup::InlineKeyboard {
                    inline_keyboard: buttons,
                }),
            })
            .await?;
        } else {
            // Even an empty question bank must use the same serialized owner.
            if resolve_user_watch(env, group_id, chat_id, true).await?
                != durable::Resolution::Verified
            {
                return Ok(());
            }
            bot.execute(SendMessage {
                            chat_id,
                            text: "✅ 验证成功！你已在群组中完成身份验证。\n\nVerification successful! You are now verified in the group."
                                .to_string(),
                            parse_mode: None,
                            entities: None,
                            reply_parameters: None,
                            reply_markup: None,
                        })
                        .await?;
        }
        return Ok(());
    }

    // Check for pending verifications via AuthHub
    let pending_groups = auth_get_pending(env, chat_id).await.unwrap_or_default();

    if pending_groups.is_empty() {
        bot.execute(SendMessage {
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

    bot.execute(SendMessage {
        chat_id,
        text: "👋 你好！检测到你有待验证的请求，请选择要验证的群组：".to_string(),
        parse_mode: None,
        entities: None,
        reply_parameters: None,
        reply_markup: Some(markup),
    })
    .await?;
    Ok(())
}

/// /chatid — get current chat ID.
async fn handle_chatid(bot: &Client<Executor>, chat_id: i64) -> Result<()> {
    let text = if chat_id < 0 {
        format!(
            "📋 当前群组 ID：{}\n\n提示：该 ID 可用于 MONITORED_GROUPS 配置。",
            chat_id
        )
    } else {
        format!("📋 当前会话 ID：{}", chat_id)
    };
    bot.execute(SendMessage {
        chat_id,
        text,
        parse_mode: None,
        entities: None,
        reply_parameters: None,
        reply_markup: None,
    })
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
        bot.execute(SendMessage {
            chat_id,
            text: "📭 没有待处理的验证请求。\n\n如果你刚加入群组，请点击群组内的验证按钮。"
                .to_string(),
            parse_mode: None,
            entities: None,
            reply_parameters: None,
            reply_markup: None,
        })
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

    bot.execute(SendMessage {
        chat_id,
        text: "你有待处理的验证请求，请点击下方按钮进行验证：".to_string(),
        parse_mode: None,
        entities: None,
        reply_parameters: None,
        reply_markup: Some(ReplyMarkup::InlineKeyboard {
            inline_keyboard: buttons,
        }),
    })
    .await?;
    Ok(())
}

/// /status in private chat — check verification status.
async fn handle_status(bot: &Client<Executor>, chat_id: i64, env: &Env) -> Result<()> {
    // Fetch pending groups via AuthHub
    let pending_groups = auth_get_pending(env, chat_id).await.unwrap_or_default();

    if pending_groups.is_empty() {
        bot.execute(SendMessage {
            chat_id,
            text: "📭 没有相关验证记录。".to_string(),
            parse_mode: None,
            entities: None,
            reply_parameters: None,
            reply_markup: None,
        })
        .await?;
        return Ok(());
    }

    let mut lines = vec!["📋 你的验证状态：".to_string()];
    for &gid in &pending_groups {
        lines.push(format!("  • 群组 {} → ⏳ 待验证", gid));
    }

    bot.execute(SendMessage {
        chat_id,
        text: lines.join("\n"),
        parse_mode: None,
        entities: None,
        reply_parameters: None,
        reply_markup: None,
    })
    .await?;
    Ok(())
}
