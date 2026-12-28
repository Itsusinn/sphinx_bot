use serde::{Deserialize, Serialize};
use turingram::client::{Client, Error as TelegramError, worker_0_8::Executor};
use turingram::methods::SendMessage;
use turingram::types::Message;
use worker::*;

use crate::{DeleteMessage, alarm_at};

const DELETE_AFTER_MS: u64 = 120_000;

#[derive(Deserialize, Serialize)]
struct CleanupJob {
    target: DeleteMessage,
    deadline_ms: u64,
}

pub(crate) async fn send_message(
    bot: &Client<Executor>,
    env: &Env,
    request: SendMessage,
) -> anyhow::Result<Message> {
    let message = bot.execute(request).await?;
    let job = CleanupJob {
        target: DeleteMessage {
            chat_id: message.chat.id,
            message_id: message.id,
        },
        deadline_ms: message.date.max(0) as u64 * 1000 + DELETE_AFTER_MS,
    };
    // Telegram has already sent the message. Replaying the webhook could send it again.
    if job.schedule(env).await.is_err()
        && let Err(error) = job.schedule(env).await
    {
        console_error!("Could not schedule Telegram message cleanup: {error}");
    }
    Ok(message)
}

impl CleanupJob {
    async fn schedule(&self, env: &Env) -> anyhow::Result<()> {
        let name = format!("{}:{}", self.target.chat_id, self.target.message_id);
        let stub = env
            .durable_object("MESSAGE_CLEANUP")?
            .id_from_name(&name)?
            .get_stub()?;
        let mut init = RequestInit::new();
        init.with_method(Method::Post)
            .with_body(Some(serde_json::to_string(self)?.into()));
        let request = Request::new_with_init("https://do/schedule", &init)?;
        let status = stub.fetch_with_request(request).await?.status_code();
        anyhow::ensure!(
            status == 200,
            "message cleanup registration returned HTTP {status}"
        );
        Ok(())
    }
}

/// Each sent message has its own alarm, so a retry cannot delay other messages.
#[durable_object]
pub struct MessageCleanup {
    state: State,
    env: Env,
}

impl DurableObject for MessageCleanup {
    fn new(state: State, env: Env) -> Self {
        Self { state, env }
    }

    async fn fetch(&self, mut req: Request) -> Result<Response> {
        if req.method() != Method::Post || req.path() != "/schedule" {
            return Response::error("Unknown action", 404);
        }
        let job: CleanupJob = req.json().await?;
        let storage = self.state.storage();
        // Submit both writes together so Durable Object storage commits them atomically.
        futures::future::try_join(
            storage.set_alarm(alarm_at(job.deadline_ms)),
            storage.put("target", job.target),
        )
        .await?;
        Response::ok("Scheduled")
    }

    async fn alarm(&self) -> Result<Response> {
        let storage = self.state.storage();
        let Some(target) = storage.get::<DeleteMessage>("target").await? else {
            return Response::ok("No target");
        };
        let token = self.env.var("TELEGRAM_BOT_TOKEN")?.to_string();
        let bot = Client::new(Executor::new(), token.trim().to_string());
        match bot.execute(target).await {
            Ok(_) => {}
            Err(TelegramError::Api {
                error_code: 400,
                description,
            }) if description.contains("message to delete not found") => {}
            Err(
                error @ TelegramError::Api {
                    error_code: 400 | 401 | 403,
                    ..
                },
            ) => {
                console_error!("Telegram refused message cleanup: {error}");
            }
            // Returning an error enables the platform's alarm retries.
            Err(error) => return Err(Error::RustError(error.to_string())),
        }
        storage.delete("target").await?;
        Response::ok("Done")
    }
}
