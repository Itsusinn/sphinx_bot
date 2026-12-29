# Sphinx Bot

A Telegram group verification bot built with Rust and [turingram](https://github.com/EAimTY/turingram), running on Cloudflare Workers.

New members are restricted (suspended) upon joining and must answer 8 random non-repeating verification questions within 80 seconds (at least 6 correct) to gain full access. Failing verification or timing out results in a 1-week ban. After passing verification, the bot optionally runs Cloudflare Workers AI anti-spam checks asynchronously on the new member's first N group messages (`text`, `caption`, and `edited_message`) within a limited observation window.

## Configuration

### Secrets (set via `wrangler secret`)

| Secret | Required | Description |
|--------|----------|-------------|
| `TELEGRAM_BOT_TOKEN` | ✅ | Bot token from [@BotFather](https://t.me/botfather) |
| `TELEGRAM_WEBHOOK_SECRET` | ✅ | A random secret shared with Telegram's `setWebhook` `secret_token`; 1–256 characters from `A-Z`, `a-z`, `0-9`, `_`, `-` |
| `BOT_USERNAME` | ✅ | Bot username without the leading `@`, used for verification links |
| `MONITORED_GROUPS` | ✅ | Comma-separated group IDs to monitor (e.g. `-1001234567890,-1009876543210`) |

Set a secret:
```powershell
# PowerShell
'-1001234567890' | npx wrangler secret put MONITORED_GROUPS
```
```bash
# Bash
echo "-1001234567890" | npx wrangler secret put MONITORED_GROUPS
```

### Anti-Spam Configuration (Cloudflare Workers AI in `wrangler.toml`)

`wrangler.toml` binds Cloudflare Workers AI (`[ai] binding = "AI"`) and configures new-member anti-spam via `[vars]`. Verification starts a per-member observation window in `UserWatchDO`. Members outside this window incur zero AI calls. Checks execute asynchronously via `ctx.wait_until(...)` so Telegram webhooks always return `200 OK` promptly, and all AI/binding/parse failures **fail open**.

**Upgrading from a version without AI checks.** On the next eligible message, the bot starts checking verified members whose records lack the `spam_watch` field and whose original window is still open. It counts up to the configured limit from that message onward. The window runs from the Telegram join time, or from the start of verification inferred from the stored deadline. Records with no reliable timestamp are skipped. Expired and exhausted watches stay closed.

When a candidate is skipped by `UserWatchDO`, the bot emits a `spam_check_skipped` event with the chat, user and message IDs, message source and reason. Reasons include `NotWatched`, `NotVerified`, `UnknownJoinTime`, `Expired`, `LimitReached`, `DuplicateMessage` and `EditLimitReached`. The event omits message text.

| Variable | Default | Description |
|----------|---------|-------------|
| `SPAM_CHECK_ENABLED` | `"true"` | Master toggle (`"true"` / `"false"`) for Workers AI anti-spam checks |
| `SPAM_AI_MODEL` | `"@cf/meta/llama-3.1-8b-instruct-fp8-fast"` | Workers AI model name used for spam classification |
| `SPAM_CHECK_MESSAGE_LIMIT` | `"5"` | Number of initial group messages (`text` / `caption`) inspected per newly verified member before automatic removal from the watch list |
| `SPAM_WATCH_TTL_SECS` | `"604800"` | Watch window expiration TTL in seconds (default 7 days) |
| `SPAM_ACTION` | `"delete"` | Action when a message is classified as spam with `spam_probability >= SPAM_CONFIDENCE_THRESHOLD` (case-insensitive; see options below) |
| `SPAM_CONFIDENCE_THRESHOLD` | `"0.8"` | Minimum `spam_probability` (`0.0`–`1.0`) required to trigger `SPAM_ACTION` |
| `SPAM_MUTE_DURATION_SECS` | `"86400"` | Mute duration in seconds for `mute` / `delete_and_restrict` (default 24 hours; valid range `60`–`31536000`) |
| `SPAM_BAN_DURATION_SECS` | `"604800"` | Ban duration in seconds for `ban` / `delete_and_ban` (default 7 days; valid range `60`–`31536000`) |

Supported `SPAM_ACTION` values (case-insensitive):
- `log` — Shadow mode: log structured JSON verdicts only without deleting, muting, or banning (**recommended when first rolling out** to observe false-positive rate in Cloudflare Workers Observability Logs).
- `delete` — Delete the spam message only (**default**).
- `mute` (or `delete_and_restrict`) — Delete the spam message and restrict (mute) the user for `SPAM_MUTE_DURATION_SECS`.
- `ban` (or `delete_and_ban`) — Delete the spam message and ban the user for `SPAM_BAN_DURATION_SECS`.

If `SPAM_ACTION` is set to an unrecognized value, the bot logs a warning and falls back safely to `log`.

### Question Bank (`config.toml`)

Edit `config.toml` in the project root to configure verification questions. It is embedded at compile time via `include_bytes!`.

```toml
[[question]]
text = "What is the capital of France?"
options = ["London", "Paris", "Berlin", "Madrid"]
correct = [1]

[[question]]
text = "Which are programming languages?"
options = ["Python", "HTML", "Rust", "CSS", "JavaScript"]
correct = [0, 2, 4]
```

- `correct` accepts an **array** of indices (0-based), supporting multiple correct answers.
- At least 8 questions are recommended; 8 unique random questions are selected per verification attempt, and the user must answer all 8 within 80 seconds with at least 6 correct to pass (if the bank has fewer than 8 questions, all unique questions are asked with a proportional 75% ceiling threshold).
- After modifying `config.toml`, **rebuild and redeploy** for changes to take effect.

### Group ID

Send `/chatid` in your group to get its ID for `MONITORED_GROUPS`.

## Setup

### Prerequisites

- Node.js & npm
- Rust & Cargo (with `wasm32-unknown-unknown` target: `rustup target add wasm32-unknown-unknown`)
- `worker-build` (`cargo install worker-build`)

### 1. Install Dependencies

```bash
npm install
```

### 2. Deploy to Cloudflare

```bash
# Login
npx wrangler login

# Set secrets
npx wrangler secret put TELEGRAM_BOT_TOKEN
npx wrangler secret put TELEGRAM_WEBHOOK_SECRET
npx wrangler secret put BOT_USERNAME
npx wrangler secret put MONITORED_GROUPS

# Deploy
npm run deploy
```

### 3. Set Webhook

For a new bot, set the Telegram webhook after deploying. When upgrading an existing bot from service-message verification, update its webhook before deploying this version. Use the exact same random secret stored in `TELEGRAM_WEBHOOK_SECRET`.

```bash
curl -X POST "https://api.telegram.org/bot<TELEGRAM_BOT_TOKEN>/setWebhook" \
  -d "url=https://sphinx-bot.your-subdomain.workers.dev" \
  -d "secret_token=<TELEGRAM_WEBHOOK_SECRET>" \
  --data-urlencode 'allowed_updates=["message","edited_message","callback_query","chat_member"]'
```

The deployed Worker uses `chat_member` updates to detect when a human member joins a monitored group. Telegram only sends these updates to bots that are group administrators and explicitly subscribe to `chat_member`. The `message` and `callback_query` subscriptions deliver commands, group messages, and quiz answers, and adding `edited_message` (optional, recommended when anti-spam is enabled) lets the bot inspect watched new members who edit benign messages into ads. Installations without the `JOIN_UPDATE_SOURCE` binding continue using `message.new_chat_members`.

POST requests with a missing or incorrect `X-Telegram-Bot-Api-Secret-Token` header receive HTTP 403. A missing or invalid Worker secret causes HTTP 500. GET is a public health check.

Confirm that `allowed_updates` includes `chat_member`:
```bash
curl "https://api.telegram.org/bot<TELEGRAM_BOT_TOKEN>/getWebhookInfo"
```

### 4. Grant Bot Admin Permissions

Add the bot as an administrator in your group with these permissions:

- **Restrict members** (`can_restrict_members`)
- **Manage tags** (`can_manage_tags`)
- **Delete messages** (`can_delete_messages`, required for `SPAM_ACTION = "delete"` / `"mute"` / `"ban"` and welcome-message cleanup)

### Local Development

Create an ignored `.dev.vars` file:

```dotenv
TELEGRAM_BOT_TOKEN=your-token
TELEGRAM_WEBHOOK_SECRET=your-random-webhook-secret
BOT_USERNAME=YourBotUsername
MONITORED_GROUPS=-1001234567890
```

Run `npm run dev`. Local webhook requests must also include the matching `X-Telegram-Bot-Api-Secret-Token` header.

### Regression Tests

Run `npm ci` and `npm test` after installing Rust's `wasm32-unknown-unknown` target and `worker-build` (see prerequisites). The test runner compiles a separate fixture under `target/` using `config.example.toml`, then executes the Worker and Durable Objects in Miniflare. Every Telegram request is intercepted by a local mock; tests do not read `.dev.vars` or contact real groups.

The suite covers webhook authentication, concurrent verification/timeout decisions, transient API failures, redelivery, and permission restoration. To rerun against the last test build, use `node scripts/test.cjs --skip-build`.

## Architecture

```
User joins group
  → restricted + tag = "suspending" (80s total deadline)
  → welcome message with button
  → user clicks → opens bot private chat via /start verify_{group_id}
  → bot draws 8 unique random questions from config.toml and edits the message in place per step
  → after all 8 answers within 80s:
      • ≥ 6 correct → unrestrict + clear tag + start new-member spam watch (first N messages / TTL)
      • < 6 correct or 80s timeout → banned for 1 week
  → for watched new members' first N group messages (text, caption, edited_message):
      • background ctx.wait_until → Workers AI JSON verdict (fail-open on error)
      • if spam & confidence ≥ threshold → execute SPAM_ACTION (log / delete / mute / ban)
```

One Durable Object per group/member serializes registration, per-step quiz answers, and timeouts, and persists the chosen outcome before applying it. Failed initialization and alarm operations are retried every 30 seconds; pending verification keeps its original 80-second deadline. Temporary failures do not clear pending state or silently lift restrictions. Successful verification removes the member's individual restrictions so the group's default permissions apply.
