const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const { test } = require('node:test');
const { setTimeout: delay } = require('node:timers/promises');
const { Miniflare, Response, Log, LogLevel } = require('miniflare');

const build = process.env.SPHINX_TEST_BUILD;
if (!build) throw new Error('Run npm test to build the isolated public question fixture.');
fs.writeFileSync(path.join(build, 'audit.mjs'), `
import main, { AuthHub as Hub, MessageCleanup as Cleanup, UserWatchDO as Watch } from './index.js';
export class AuthHub {
  constructor(state, env) { this.inner = new Hub(state, env); this.state = state; }
  async fetch(req) {
    const url = new URL(req.url);
    if (url.pathname === '/audit-fail') {
      await this.state.storage.put('audit-fail', url.searchParams.get('action'));
      return new Response('Armed');
    }
    if (await this.state.storage.get('audit-fail') === url.pathname.slice(1)) {
      await this.state.storage.delete('audit-fail');
      return new Response('Injected AuthHub failure', { status: 503 });
    }
    return this.inner.fetch(req);
  }
}
export class UserWatchDO {
  constructor(state, env) { this.inner = new Watch(state, env); this.state = state; this.env = env; }
  async fetch(req) {
    const action = new URL(req.url).pathname;
    if (action === '/audit-restart') {
      this.inner = new Watch(this.state, this.env);
      return new Response('Recreated from persisted state');
    }
    if (action === '/audit-legacy') {
      await this.state.storage.put(await req.json());
      return new Response('Legacy state seeded');
    }
    if (action === '/audit-expire-ban') {
      const watch = await this.state.storage.get('watch');
      watch.ban_until = 1;
      await this.state.storage.put('watch', watch);
      return new Response('Expired ban deadline seeded');
    }
    if (action === '/audit-expire-deadline') {
      const watch = await this.state.storage.get('watch');
      if (watch) {
        watch.deadline_ms = Date.now() - 1;
        await this.state.storage.put('watch', watch);
      }
      return new Response('Expired verification deadline seeded');
    }
    if (action === '/audit-expire-spam-watch') {
      const watch = await this.state.storage.get('watch');
      if (watch?.spam_watch) {
        watch.spam_watch.expires_at_ms = Date.now() - 1;
        await this.state.storage.put('watch', watch);
      }
      return new Response('Expired spam watch TTL seeded');
    }
    if (action === '/audit-alarm') {
      if (new URL(req.url).searchParams.get('due') === 'true') {
        // Simulate reaching the stored deadline without wall-clock sleeps.
        const watch = await this.state.storage.get('watch');
        if (watch?.decision === 'Pending' && watch.deadline_ms) {
          watch.deadline_ms = Date.now() - 1;
          await this.state.storage.put('watch', watch);
        }
      }
      // Match platform semantics: the fired alarm is no longer pending.
      await this.state.storage.deleteAlarm();
      try { return await this.inner.alarm(); }
      catch (e) { return new Response(String(e), { status: 503 }); }
    }
    if (action === '/audit-state') return Response.json({
      values: Object.fromEntries(await this.state.storage.list()),
      alarm: await this.state.storage.getAlarm(),
    });
    return this.inner.fetch(req);
  }
  alarm() { return this.inner.alarm(); }
}
export class MessageCleanup {
  constructor(state, env) { this.inner = new Cleanup(state, env); this.storage = state.storage; }
  async fetch(req) {
    switch (new URL(req.url).pathname) {
      case '/audit-state': return Response.json({
        target: await this.storage.get('target'), alarm: await this.storage.getAlarm(),
      });
      case '/audit-expire':
        await this.storage.setAlarm(Date.now());
        return new Response('Expiration advanced');
      default: return this.inner.fetch(req);
    }
  }
  alarm() { return this.inner.alarm(); }
}
const pendingBackground = new Set();
class Ai {
  async run(model, input) {
    const res = await fetch('https://ai.mock/run', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ model, input }),
    });
    const text = await res.text();
    if (!res.ok) {
      throw new Error(text || \`AI mock HTTP \${res.status}\`);
    }
    return JSON.parse(text);
  }
}
export default {
  async fetch(req, env, ctx) {
    if (new URL(req.url).pathname === '/__audit_drain') {
      while (pendingBackground.size > 0) {
        await Promise.allSettled([...pendingBackground]);
      }
      return new Response('Drained');
    }
    const aiInstance = new Ai();
    const wrappedEnv = env.AUDIT_OMIT_AI === 'true'
      ? env
      : new Proxy(env, {
          get(target, prop) {
            if (prop === 'AI') return aiInstance;
            return Reflect.get(target, prop, target);
          },
        });
    const wrappedCtx = {
      waitUntil(promise) {
        const tracked = Promise.resolve(promise).finally(() => pendingBackground.delete(tracked));
        pendingBackground.add(tracked);
        ctx.waitUntil(tracked);
      },
      passThroughOnException() {
        ctx.passThroughOnException();
      },
    };
    return new main(wrappedCtx, wrappedEnv).fetch(req);
  },
};
`);
const secret = 'local-regression-secret';
const group = -1001;
const exampleCorrect = [[1], [1], [2], [3], [0, 2, 4], [1], [2], [0], [2], [2]];
const user = id => ({ id, is_bot: false, first_name: 'Regression' });
const chat = id => ({ id, type: id > 0 ? 'private' : 'supergroup' });
const json = body => new Response(JSON.stringify(body), { headers: { 'content-type': 'application/json' } });
const latch = () => {
  let resolve;
  const promise = new Promise(r => { resolve = r; });
  return { promise, resolve };
};

function parseAnswerData(data) {
  const parts = data.split(':');
  assert.equal(parts[0], 'answer');
  assert.equal(parts.length, 6);
  return {
    groupId: Number(parts[1]),
    attempt: Number(parts[2]),
    step: Number(parts[3]),
    qIdx: Number(parts[4]),
    optIdx: Number(parts[5]),
  };
}

async function fixture(t, overrides = {}) {
  const calls = [], aiCalls = [], sent = [], members = new Map(), failures = new Map(), holds = [];
  const activeQuizMsg = new Map();
  let aiHandler = async () => ({
    status: 200,
    body: { response: JSON.stringify({ is_spam: false, spam_probability: 0.05, reason: 'clean' }) },
  });
  let sequence = 1000;
  const mf = new Miniflare({
    log: new Log(LogLevel.NONE), modules: true, scriptPath: path.join(build, 'audit.mjs'),
    modulesRules: [
      { type: 'ESModule', include: ['**/*.js', '**/*.mjs'] },
      { type: 'CompiledWasm', include: ['**/*.wasm'] },
    ],
    compatibilityDate: '2024-04-24',
    bindings: Object.fromEntries(Object.entries({
      TELEGRAM_BOT_TOKEN: '000:FAKE_LOCAL_ONLY', BOT_USERNAME: 'RegressionBot',
      MONITORED_GROUPS: String(group), TELEGRAM_WEBHOOK_SECRET: secret, ...overrides,
    }).filter(([, value]) => value !== undefined)),
    durableObjects: {
      AUTH_HUB: { className: 'AuthHub', useSQLite: true },
      MESSAGE_CLEANUP: { className: 'MessageCleanup', useSQLite: true },
      USER_WATCH_DO: { className: 'UserWatchDO', useSQLite: true },
    },
    // Every outbound request is intercepted. No real Telegram or AI endpoint is contacted.
    outboundService: async req => {
      const url = new URL(req.url);
      if (url.hostname === 'ai.mock') {
        const payload = await req.json();
        aiCalls.push(payload);
        const res = await aiHandler(payload, aiCalls.length);
        if (res.status && res.status >= 400) {
          return new Response(typeof res.body === 'string' ? res.body : JSON.stringify(res.body), {
            status: res.status,
          });
        }
        return json(res.body);
      }
      assert.equal(url.hostname, 'api.telegram.org');
      const method = url.pathname.split('/').pop();
      const p = await req.json();
      calls.push({ method, p });
      const failure = failures.get(method);
      if (failure && failure.remaining > 0 && failure.predicate(p)) {
        failure.remaining--;
        return json({ ok: false, error_code: 429, description: 'injected transient failure' });
      }
      const member = members.get(p.user_id);
      let result = true;
      if (method === 'getChatMember') result = { ...(member || { status: 'administrator', tag: '' }), user: user(p.user_id) };
      const hold = holds.find(h => !h.used && h.method === method && h.predicate(p));
      if (hold) { hold.used = true; hold.started.resolve(); await hold.release.promise; }
      if (method === 'setChatMemberTag' && member) member.tag = p.tag;
      if (method === 'restrictChatMember' && member) {
        member.permissions = p.permissions;
        member.status = Object.values(p.permissions).every(Boolean) ? 'member' : 'restricted';
      }
      if (method === 'banChatMember' && member) member.status = 'kicked';
      if (method === 'sendMessage') {
        result = { message_id: ++sequence, date: Math.floor(Date.now() / 1000), chat: chat(p.chat_id), text: p.text };
        sent.push(result);
        if (p.chat_id > 0 && p.reply_markup?.inline_keyboard) {
          activeQuizMsg.set(p.chat_id, {
            message_id: result.message_id,
            text: p.text,
            inline_keyboard: p.reply_markup.inline_keyboard,
          });
        }
      }
      if (method === 'editMessageText') {
        result = { message_id: p.message_id, date: Math.floor(Date.now() / 1000), chat: chat(p.chat_id), text: p.text };
        if (p.chat_id > 0) {
          activeQuizMsg.set(p.chat_id, {
            message_id: p.message_id,
            text: p.text,
            inline_keyboard: p.reply_markup?.inline_keyboard ?? null,
          });
        }
      }
      if (method === 'editMessageReplyMarkup' && p.chat_id > 0) {
        const current = activeQuizMsg.get(p.chat_id);
        if (current && current.message_id === p.message_id) {
          current.inline_keyboard = p.reply_markup?.inline_keyboard ?? null;
        }
      }
      return json({ ok: true, result });
    },
  });
  t.after(() => { for (const h of holds) h.release.resolve(); return mf.dispose(); });
  const post = (update, headers = { 'X-Telegram-Bot-Api-Secret-Token': secret }) => mf.dispatchFetch('https://test.invalid/', {
    method: 'POST', headers, body: JSON.stringify(update),
  });
  const message = (uid, text, cid = uid, mid = ++sequence) => ({ update_id: ++sequence, message: {
    message_id: mid, date: 1, chat: chat(cid), from: user(uid), text,
  } });
  const captionMessage = (uid, caption, cid = group, mid = ++sequence) => ({ update_id: ++sequence, message: {
    message_id: mid, date: 1, chat: chat(cid), from: user(uid), photo: [{ file_id: 'photo_1' }], caption,
  } });
  const stickerMessage = (uid, cid = group, mid = ++sequence) => ({ update_id: ++sequence, message: {
    message_id: mid, date: 1, chat: chat(cid), from: user(uid), sticker: { file_id: 'sticker_1' },
  } });
  const editedMessage = (uid, text, mid, cid = group) => ({ update_id: ++sequence, edited_message: {
    message_id: mid, date: 1, edit_date: 2, chat: chat(cid), from: user(uid), text,
  } });
  const editedCaptionMessage = (uid, caption, mid, cid = group) => ({ update_id: ++sequence, edited_message: {
    message_id: mid, date: 1, edit_date: 2, chat: chat(cid), from: user(uid), photo: [{ file_id: 'photo_1' }], caption,
  } });
  const joinUpdate = uid => ({ update_id: ++sequence, message: {
    message_id: ++sequence, date: 1, chat: chat(group), from: user(uid), new_chat_members: [user(uid)],
  } });
  const memberUpdate = (uid, oldStatus = { status: 'left' }, newStatus = { status: 'member' }) => ({
    update_id: ++sequence,
    chat_member: {
      chat: chat(group), date: 100, from: user(41),
      old_chat_member: { user: user(uid), ...oldStatus },
      new_chat_member: { user: user(uid), ...newStatus },
    },
  });
  const callbackFromMsg = (uid, msg, wantCorrect = true) => {
    assert(msg?.inline_keyboard, `no active quiz keyboard for user ${uid}`);
    const buttons = msg.inline_keyboard.flat().map(btn => ({ btn, parsed: parseAnswerData(btn.callback_data) }));
    const chosen = buttons.find(({ parsed }) => exampleCorrect[parsed.qIdx].includes(parsed.optIdx) === wantCorrect);
    assert(chosen, `could not find ${wantCorrect ? 'correct' : 'wrong'} option for question ${buttons[0].parsed.qIdx}`);
    return {
      update_id: ++sequence,
      callback_query: {
        id: String(++sequence),
        from: user(uid),
        message: { message_id: msg.message_id, date: 1, chat: chat(uid), text: msg.text },
        data: chosen.btn.callback_data,
      },
    };
  };
  async function watch(uid) {
    const ns = await mf.getDurableObjectNamespace('USER_WATCH_DO');
    return ns.get(ns.idFromName(`watch_${group}_${uid}`));
  }
  const api = {
    mf, calls, aiCalls, sent, members, activeQuizMsg, post, message, captionMessage, stickerMessage,
    editedMessage, editedCaptionMessage, joinUpdate, memberUpdate,
    setAiHandler(fn) { aiHandler = fn; },
    async drainBackground() {
      const res = await mf.dispatchFetch('https://test.invalid/__audit_drain');
      assert.equal(res.status, 200);
    },
    async cleanup(message) {
      const ns = await mf.getDurableObjectNamespace('MESSAGE_CLEANUP');
      return ns.get(ns.idFromName(`${message.chat.id}:${message.message_id}`));
    },
    fail(method, remaining = 1, predicate = () => true) { failures.set(method, { remaining, predicate }); },
    hold(method, predicate = () => true) {
      const h = { method, predicate, started: latch(), release: latch(), used: false };
      holds.push(h); return h;
    },
    async join(uid) {
      members.set(uid, { status: 'member', tag: '' });
      const response = await post(joinUpdate(uid));
      assert.equal(response.status, 200);
      assert.equal(members.get(uid).tag, 'suspending');
    },
    async startQuiz(uid) {
      const response = await post(message(uid, `/start verify_${group}`));
      assert.equal(response.status, 200);
      return activeQuizMsg.get(uid);
    },
    stepUpdate(uid, wantCorrect = true) {
      return callbackFromMsg(uid, activeQuizMsg.get(uid), wantCorrect);
    },
    async prepareFinalStep(uid, priorCorrect = 7) {
      await api.startQuiz(uid);
      const seenQuestions = [];
      for (let step = 0; step < 7; step++) {
        const current = activeQuizMsg.get(uid);
        assert(current?.text.includes(`第 ${step + 1}/8 题`), `expected step ${step + 1}/8 in ${current?.text}`);
        const update = callbackFromMsg(uid, current, step < priorCorrect);
        seenQuestions.push(parseAnswerData(update.callback_query.data).qIdx);
        assert.equal((await post(update)).status, 200);
        // Must never settle early before all 8 questions are answered.
        assert.equal(members.get(uid).tag, 'suspending');
      }
      const finalMsg = activeQuizMsg.get(uid);
      assert(finalMsg?.text.includes('第 8/8 题'));
      return { seenQuestions, finalMsg };
    },
    async completeQuiz(uid, correctCount = 8) {
      const priorCorrect = Math.min(correctCount, 7);
      const finalCorrect = correctCount > priorCorrect;
      const { seenQuestions, finalMsg } = await api.prepareFinalStep(uid, priorCorrect);
      const finalUpdate = callbackFromMsg(uid, finalMsg, finalCorrect);
      seenQuestions.push(parseAnswerData(finalUpdate.callback_query.data).qIdx);
      const response = await post(finalUpdate);
      return { response, seenQuestions, finalUpdate };
    },
    async alarm(uid) { return (await watch(uid)).fetch('https://do/audit-alarm?due=true'); },
    async earlyAlarm(uid) { return (await watch(uid)).fetch('https://do/audit-alarm'); },
    async state(uid) { return (await (await watch(uid)).fetch('https://do/audit-state')).json(); },
    async restart(uid) { return (await watch(uid)).fetch('https://do/audit-restart'); },
    async expireBan(uid) { return (await watch(uid)).fetch('https://do/audit-expire-ban'); },
    async expireDeadline(uid) { return (await watch(uid)).fetch('https://do/audit-expire-deadline'); },
    async expireSpamWatch(uid) { return (await watch(uid)).fetch('https://do/audit-expire-spam-watch'); },
    async seedWatch(uid, fields) {
      const record = { chat_id: group, user_id: uid, join_id: 0, msg_id: 100,
        decision: 'Verified', ban_until: 0, ...fields };
      const res = await (await watch(uid)).fetch('https://do/audit-legacy', {
        method: 'POST', body: JSON.stringify({ watch: record }),
      });
      assert.equal(res.status, 200);
    },
    async seedLegacy(uid) {
      members.set(uid, { status: 'restricted', tag: 'suspending' });
      await (await watch(uid)).fetch('https://do/audit-legacy', {method:'POST', body:JSON.stringify({chat_id:group,user_id:uid,msg_id:100})});
      const ns = await mf.getDurableObjectNamespace('AUTH_HUB');
      await ns.get(ns.idFromName('global')).fetch(`https://do/add_pending?user_id=${uid}&group_id=${group}`, {method:'POST'});
    },
    async pending(uid) {
      const ns = await mf.getDurableObjectNamespace('AUTH_HUB');
      return (await ns.get(ns.idFromName('global')).fetch(`https://do/get_pending?user_id=${uid}`)).json();
    },
    async failAuth(action) {
      const ns = await mf.getDurableObjectNamespace('AUTH_HUB');
      return ns.get(ns.idFromName('global')).fetch(`https://do/audit-fail?action=${action}`);
    },
  };
  return api;
}

test('bot messages schedule independent two-minute cleanups and transient deletion failures retry', { timeout: 15000 }, async t => {
  const f = await fixture(t);
  const updates = [f.message(130, '/help'), f.message(131, '/chatid', group), f.message(132, '/help', group)];
  for (const response of await Promise.all(updates.map(update => f.post(update)))) {
    assert.equal(response.status, 200);
  }
  assert.equal(f.sent.length, updates.length);

  const cleanups = await Promise.all(f.sent.map(message => f.cleanup(message)));
  const state = async stub => (await stub.fetch('https://do/audit-state')).json();
  for (const [index, message] of f.sent.entries()) {
    assert.deepEqual(await state(cleanups[index]), {
      target: { chat_id: message.chat.id, message_id: message.message_id },
      alarm: (message.date + 120) * 1000,
    });
  }
  const deletions = () => f.calls.filter(call => call.method === 'deleteMessage').map(call => call.p);
  assert.deepEqual(deletions(), []);

  const retryTarget = f.sent.find(message => message.chat.id === 130).message_id;
  f.fail('deleteMessage', 1, payload => payload.message_id === retryTarget);
  for (const stub of cleanups) assert.equal((await stub.fetch('https://do/audit-expire')).status, 200);
  const deadline = Date.now() + 8000;
  while ((await Promise.all(cleanups.map(state))).some(current => current.target)) {
    assert(Date.now() < deadline, 'alarms should delete the bot messages and clear their targets');
    await delay(50);
  }

  const expected = f.sent.map(message => ({ chat_id: message.chat.id, message_id: message.message_id }));
  expected.push({ chat_id: 130, message_id: retryTarget });
  assert.deepEqual(deletions().sort((a, b) => a.message_id - b.message_id), expected.sort((a, b) => a.message_id - b.message_id));
});

test('8-question quiz draws 8 unique questions, edits in place, passes with 6/8 and fails with 5/8', { timeout: 15000 }, async t => {
  const f = await fixture(t);

  // User 201: 6/8 correct -> pass
  await f.join(201);
  const passState = await f.state(201);
  const remainingMs = passState.values.watch.deadline_ms - Date.now();
  assert(remainingMs > 70_000 && remainingMs <= 80_500, `expected ~80s deadline, got ${remainingMs}ms`);

  const passRes = await f.completeQuiz(201, 6);
  assert.equal(passRes.response.status, 200);
  assert.equal(passRes.seenQuestions.length, 8);
  assert.equal(new Set(passRes.seenQuestions).size, 8, 'all 8 questions must be unique');
  assert.equal(f.members.get(201).status, 'member');
  assert.equal(f.members.get(201).tag, '');
  assert.deepEqual(await f.pending(201), []);
  // Quiz message was sent once and edited in place for steps 2..8 + final result
  const user201Sent = f.sent.filter(m => m.chat.id === 201);
  const user201Edits = f.calls.filter(c => c.method === 'editMessageText' && c.p.chat_id === 201);
  assert.equal(user201Sent.length, 1);
  assert.equal(user201Edits.length, 8);

  // User 202: 5/8 correct -> fail and ban
  await f.join(202);
  const failRes = await f.completeQuiz(202, 5);
  assert.equal(failRes.response.status, 200);
  assert.equal(failRes.seenQuestions.length, 8);
  assert.equal(new Set(failRes.seenQuestions).size, 8);
  assert.equal(f.members.get(202).status, 'kicked');
  assert.deepEqual(await f.pending(202), []);
});

test('80-second timeout rejects late quiz answer and bans user', { timeout: 15000 }, async t => {
  const f = await fixture(t);
  await f.join(203);
  await f.startQuiz(203);
  await f.expireDeadline(203);
  const lateAnswer = f.stepUpdate(203, true);
  assert.equal((await f.post(lateAnswer)).status, 200);
  assert.equal(f.members.get(203).status, 'kicked');
  assert.deepEqual(await f.pending(203), []);
});

test('duplicate concurrent clicks on the same step are idempotent and preserve active keyboard', { timeout: 15000 }, async t => {
  const f = await fixture(t);
  await f.join(204);
  const initialMsg = await f.startQuiz(204);
  const click1 = f.stepUpdate(204, true);
  const click2 = { ...click1, update_id: click1.update_id + 900, callback_query: { ...click1.callback_query, id: `${click1.callback_query.id}_dup` } };
  const [r1, r2] = await Promise.all([f.post(click1), f.post(click2)]);
  assert.equal(r1.status, 200);
  assert.equal(r2.status, 200);

  const st = await f.state(204);
  assert.equal(st.values.watch.quiz.current_step, 1);
  assert.equal(st.values.watch.quiz.correct_count, 1);
  // Active message must still have step 2's keyboard intact
  assert(f.activeQuizMsg.get(204).inline_keyboard !== null);
  assert(f.activeQuizMsg.get(204).text.includes('第 2/8 题'));
  assert.equal(f.activeQuizMsg.get(204).message_id, initialMsg.message_id);
});

test('re-sending /start mid-quiz resumes at the current step without resetting questions or score', { timeout: 15000 }, async t => {
  const f = await fixture(t);
  await f.join(205);
  await f.startQuiz(205);
  assert.equal((await f.post(f.stepUpdate(205, true))).status, 200);
  assert.equal((await f.post(f.stepUpdate(205, false))).status, 200);

  const before = await f.state(205);
  assert.equal(before.values.watch.quiz.current_step, 2);
  assert.equal(before.values.watch.quiz.correct_count, 1);

  const resumed = await f.startQuiz(205);
  assert(resumed.text.includes('第 3/8 题'));
  const after = await f.state(205);
  assert.deepEqual(after.values.watch.quiz.question_indices, before.values.watch.quiz.question_indices);
  assert.equal(after.values.watch.quiz.current_step, 2);
  assert.equal(after.values.watch.quiz.correct_count, 1);
});

test('membership-only joins require verification once and stale redelivery cannot replace a later join', { timeout: 15000 }, async t => {
  const f = await fixture(t, { JOIN_UPDATE_SOURCE: 'chat_member' });
  const uid = 120;
  f.members.set(uid, { status: 'member', tag: '' });
  const first = f.memberUpdate(uid);
  first.chat_member.via_join_request = true;
  assert.equal((await f.post(first)).status, 200);
  assert.equal(f.members.get(uid).tag, 'suspending');
  assert.deepEqual(await f.pending(uid), [group]);

  assert.equal((await f.completeQuiz(uid, 8)).response.status, 200);
  assert.equal((await f.post(first)).status, 200);
  assert.equal((await f.post(f.joinUpdate(uid))).status, 200);
  assert.equal(f.members.get(uid).status, 'member');

  const rejoin = f.memberUpdate(uid);
  // Telegram may reset the update ID after a week without updates.
  rejoin.chat_member.date += 7 * 86400 + 1;
  rejoin.update_id = 1;
  assert.equal((await f.post(rejoin)).status, 200);
  assert.equal((await f.post(first)).status, 200);
  assert.equal(f.members.get(uid).tag, 'suspending');
  assert.equal(f.calls.filter(c => c.method === 'restrictChatMember' && !c.p.permissions.can_send_messages).length, 2);
});

test('membership updates ignore promotions, in-place restrictions, exits, and bot accounts', { timeout: 15000 }, async t => {
  const f = await fixture(t, { JOIN_UPDATE_SOURCE: 'chat_member' });
  const member = { status: 'member' };
  const restricted = { status: 'restricted', is_member: true };
  const left = { status: 'left' };
  const unmonitored = f.memberUpdate(121);
  unmonitored.chat_member.chat.id = -1002;
  const updates = [
    unmonitored,
    f.memberUpdate(121, member, { status: 'administrator' }),
    f.memberUpdate(121, member, restricted),
    f.memberUpdate(121, restricted, member),
    f.memberUpdate(121, restricted, left),
    f.memberUpdate(121, left, { status: 'restricted', is_member: false }),
    f.memberUpdate(121, left, { status: 'member', user: { ...user(121), is_bot: true } }),
  ];
  for (const update of updates) assert.equal((await f.post(update)).status, 200);
  assert.deepEqual(f.calls, []);

  f.members.set(121, { status: 'restricted', tag: '' });
  assert.equal((await f.post(f.memberUpdate(121, { status: 'restricted', is_member: false }, restricted))).status, 200);
  assert.equal(f.members.get(121).tag, 'suspending');
});

test('unsigned and incorrectly signed admin commands have no side effects', { timeout: 15000 }, async t => {
  const f = await fixture(t);
  for (const headers of [{}, { 'X-Telegram-Bot-Api-Secret-Token': 'wrong' }]) {
    assert.equal((await f.post(f.message(999, '/unban 123', group), headers)).status, 403);
  }
  assert.equal(f.calls.length, 0);
  assert.equal((await f.post(f.message(999, '/unban 123', group))).status, 200);
  assert(f.calls.some(c => c.method === 'unbanChatMember' && c.p.user_id === 123));
});

test('invalid secret configuration fails closed but health check is available', { timeout: 15000 }, async t => {
  const f = await fixture(t, { TELEGRAM_WEBHOOK_SECRET: '' });
  assert.equal((await f.post(f.message(999, '/unban 123', group))).status, 500);
  assert.equal(f.calls.length, 0);
  assert.equal((await f.mf.dispatchFetch('https://test.invalid/')).status, 200);
});

test('missing webhook secret rejects even otherwise valid requests', { timeout: 15000 }, async t => {
  const f = await fixture(t, { TELEGRAM_WEBHOOK_SECRET: undefined });
  assert.equal((await f.post(f.message(999, '/unban 123', group))).status, 500);
  assert.equal(f.calls.length, 0);
});

test('failed wrong-answer ban retains verification state and is retryable', { timeout: 15000 }, async t => {
  const f = await fixture(t); await f.join(101);
  await f.prepareFinalStep(101, 4);
  const update = f.stepUpdate(101, false);
  f.fail('banChatMember');
  assert((await f.post(update)).status >= 500);
  assert.equal(f.members.get(101).tag, 'suspending');
  assert.notEqual(f.members.get(101).status, 'kicked');
  assert.deepEqual(await f.pending(101), [group]);
  assert.equal((await f.post(update)).status, 200);
  assert.equal(f.members.get(101).status, 'kicked');
  assert.deepEqual(await f.pending(101), []);
});

test('timeout lookup errors remain eligible for retry', { timeout: 15000 }, async t => {
  const f = await fixture(t); await f.join(102); f.fail('getChatMember');
  const response = await f.alarm(102);
  assert(response.status >= 500 || (await f.state(102)).alarm !== null);
  assert.equal(f.members.get(102).tag, 'suspending');
  assert.deepEqual(await f.pending(102), [group]);
  assert.equal((await f.alarm(102)).status, 200);
  assert.equal(f.members.get(102).status, 'kicked');
});

test('failed timeout ban keeps state until a successful retry', { timeout: 15000 }, async t => {
  const f = await fixture(t); await f.join(103); f.fail('banChatMember');
  const response = await f.alarm(103);
  assert(response.status >= 500 || (await f.state(103)).alarm !== null);
  assert.equal(f.members.get(103).tag, 'suspending');
  assert.deepEqual(await f.pending(103), [group]);
  assert.equal((await f.alarm(103)).status, 200);
  assert.equal(f.members.get(103).status, 'kicked');
  assert.deepEqual(await f.pending(103), []);
});

test('verification restores every permission and later alarm cannot ban', { timeout: 15000 }, async t => {
  const f = await fixture(t); await f.join(104);
  const [welcome] = f.sent;
  const cleanup = await f.cleanup(welcome);
  assert.equal((await (await cleanup.fetch('https://do/audit-state')).json()).alarm, (welcome.date + 120) * 1000);
  assert.equal((await f.completeQuiz(104, 8)).response.status, 200);
  assert(f.calls.some(call => call.method === 'deleteMessage' && call.p.chat_id === group && call.p.message_id === welcome.message_id));
  const grant = f.calls.find(c => c.method === 'restrictChatMember' && c.p.user_id === 104 && c.p.permissions.can_send_messages);
  assert(grant); assert(Object.values(grant.p.permissions).every(v => v === true));
  assert.equal(grant.p.permissions.can_react_to_messages, true);
  assert.equal(grant.p.permissions.can_edit_tag, true);
  const suspension = f.calls.find(c => c.method === 'restrictChatMember' && c.p.user_id === 104 && !c.p.permissions.can_send_messages);
  assert.equal(suspension.p.permissions.can_react_to_messages, false);
  assert.equal(suspension.p.permissions.can_edit_tag, false);
  assert.equal(f.members.get(104).status, 'member');
  assert.deepEqual(await f.pending(104), []);
  await f.alarm(104);
  assert(!f.calls.some(c => c.method === 'banChatMember' && c.p.user_id === 104));
});

test('partial join failure returns retryable status and redelivery completes setup', { timeout: 15000 }, async t => {
  const f = await fixture(t); const uid = 105;
  f.members.set(uid, { status: 'member', tag: '' });
  const update = f.joinUpdate(uid); f.fail('setChatMemberTag');
  assert((await f.post(update)).status >= 500);
  assert.equal((await f.post(update)).status, 200);
  assert.equal(f.members.get(uid).tag, 'suspending');
  assert.deepEqual(await f.pending(uid), [group]);
  assert((await f.state(uid)).alarm !== null);
});

test('an answer in progress excludes timeout and conflicting answers', { timeout: 15000 }, async t => {
  const f = await fixture(t); const uid = 106; await f.join(uid);
  await f.prepareFinalStep(uid, 7);
  const finalCorrect = f.stepUpdate(uid, true);
  const finalWrong = f.stepUpdate(uid, false);
  const grant = f.hold('restrictChatMember', p => p.user_id === uid && p.permissions.can_send_messages);
  const answer = f.post(finalCorrect);
  await grant.started.promise;
  const alarm = f.alarm(uid);
  const wrong = f.post(finalWrong);
  try {
    // Let both requests arrive while the successful Telegram operation is held.
    await new Promise(resolve => setTimeout(resolve, 100));
    assert(!f.calls.some(c => c.method === 'banChatMember' && c.p.user_id === uid));
  } finally { grant.release.resolve(); }
  await Promise.all([answer, alarm, wrong]);
  assert(!f.calls.some(c => c.method === 'banChatMember' && c.p.user_id === uid));
  assert.equal(f.calls.filter(c => c.method === 'restrictChatMember' && c.p.user_id === uid && c.p.permissions.can_send_messages).length, 1);
});

test('timeout already executing cannot be followed by successful verification', { timeout: 15000 }, async t => {
  const f = await fixture(t); const uid = 107; await f.join(uid);
  await f.prepareFinalStep(uid, 7);
  const finalCorrect = f.stepUpdate(uid, true);
  const lookup = f.hold('getChatMember', p => p.user_id === uid);
  const alarm = f.alarm(uid);
  await lookup.started.promise;
  const answer = f.post(finalCorrect);
  try {
    await new Promise(resolve => setTimeout(resolve, 100));
  } finally { lookup.release.resolve(); }
  await Promise.all([alarm, answer]);
  assert.equal(f.members.get(uid).status, 'kicked');
  assert(!f.calls.some(c => c.method === 'restrictChatMember' && c.p.user_id === uid && c.p.permissions.can_send_messages));
  assert(!f.calls.some(c => c.method === 'answerCallbackQuery' && c.p.text?.includes('验证通过')));
});

test('cleanup failure resumes without reversing or reapplying successful verification', { timeout: 15000 }, async t => {
  const f = await fixture(t); const uid = 108; await f.join(uid);
  await f.prepareFinalStep(uid, 7);
  const finalCorrect = f.stepUpdate(uid, true);
  await f.failAuth('remove_pending');
  assert((await f.post(finalCorrect)).status >= 500);
  assert.equal(f.members.get(uid).tag, '');
  assert.deepEqual(await f.pending(uid), [group]);
  assert((await f.state(uid)).alarm !== null);
  assert.equal((await f.alarm(uid)).status, 200);
  assert.deepEqual(await f.pending(uid), []);
  assert(!f.calls.some(c => c.method === 'banChatMember' && c.p.user_id === uid));
  assert.equal(f.calls.filter(c => c.method === 'restrictChatMember' && c.p.user_id === uid && c.p.permissions.can_send_messages).length, 1);
});

test('batch join redelivery does not suspend an already verified batch member again', { timeout: 15000 }, async t => {
  const f = await fixture(t); const first = 109, second = 110;
  for (const uid of [first, second]) f.members.set(uid, { status: 'member', tag: '' });
  const update = f.joinUpdate(first); update.message.new_chat_members.push(user(second));
  f.fail('setChatMemberTag', 1, p => p.user_id === second);
  assert((await f.post(update)).status >= 500);
  assert.equal((await f.completeQuiz(first, 8)).response.status, 200);
  const firstCalls = f.calls.filter(c => c.method === 'restrictChatMember' && c.p.user_id === first).length;
  assert.equal((await f.post(update)).status, 200);
  assert.equal(f.calls.filter(c => c.method === 'restrictChatMember' && c.p.user_id === first).length, firstCalls);
  assert.equal(f.members.get(first).tag, '');
  assert.deepEqual(await f.pending(first), []);
  assert.equal(f.members.get(second).tag, 'suspending');
  assert((await f.state(second)).alarm !== null);
});

test('AuthHub add failure is not mistaken for successful registration', { timeout: 15000 }, async t => {
  const f = await fixture(t); const uid = 111;
  f.members.set(uid, { status: 'member', tag: '' });
  const update = f.joinUpdate(uid); await f.failAuth('add_pending');
  assert((await f.post(update)).status >= 500);
  assert.equal((await f.post(update)).status, 200);
  assert.deepEqual(await f.pending(uid), [group]);
  assert.equal(f.members.get(uid).tag, 'suspending');
});

test('partial verification failure cannot be converted into a ban by a new answer', { timeout: 15000 }, async t => {
  const f = await fixture(t); const uid = 112; await f.join(uid);
  await f.prepareFinalStep(uid, 7);
  const finalCorrect = f.stepUpdate(uid, true);
  const finalWrong = f.stepUpdate(uid, false);
  f.fail('setChatMemberTag');
  assert((await f.post(finalCorrect)).status >= 500);
  await f.post(finalWrong);
  assert.equal((await f.alarm(uid)).status, 200);
  assert(!f.calls.some(c => c.method === 'banChatMember' && c.p.user_id === uid));
  assert.equal(f.members.get(uid).tag, '');
  assert.deepEqual(await f.pending(uid), []);
});

test('failed ban decision survives a new Rust Durable Object instance', { timeout: 15000 }, async t => {
  const f = await fixture(t); const uid = 113; await f.join(uid);
  await f.prepareFinalStep(uid, 4);
  const finalWrong = f.stepUpdate(uid, false);
  const finalCorrect = f.stepUpdate(uid, true);
  f.fail('banChatMember');
  assert((await f.post(finalWrong)).status >= 500);
  await f.restart(uid);
  await f.post(finalCorrect);
  assert.equal((await f.alarm(uid)).status, 200);
  assert.equal(f.members.get(uid).status, 'kicked');
  assert(!f.calls.some(c => c.method === 'restrictChatMember' && c.p.user_id === uid && c.p.permissions.can_send_messages));
});

test('legacy pending watches remain verifiable after the state migration', { timeout: 15000 }, async t => {
  const f = await fixture(t); const uid = 114; await f.seedLegacy(uid);
  assert.equal((await f.completeQuiz(uid, 6)).response.status, 200);
  assert.equal(f.members.get(uid).tag, '');
  assert.deepEqual(await f.pending(uid), []);
  await f.alarm(uid);
  assert(!f.calls.some(c => c.method === 'banChatMember' && c.p.user_id === uid));
});

test('initialization can recover from an alarm without webhook redelivery', { timeout: 15000 }, async t => {
  const f = await fixture(t); const uid = 115;
  f.members.set(uid, { status: 'member', tag: '' });
  f.fail('sendMessage');
  assert((await f.post(f.joinUpdate(uid))).status >= 500);
  assert((await f.state(uid)).alarm !== null);
  const restricts = f.calls.filter(c => c.method === 'restrictChatMember' && c.p.user_id === uid);
  assert.equal(restricts.length, 1);
  assert(restricts[0].p.until_date === undefined || restricts[0].p.until_date === 0);
  await f.restart(uid);
  assert.equal((await f.alarm(uid)).status, 200);
  assert.equal(f.members.get(uid).tag, 'suspending');
  assert.deepEqual(await f.pending(uid), [group]);
  assert((await f.state(uid)).alarm !== null);
  assert.equal(f.calls.filter(c => c.method === 'restrictChatMember' && c.p.user_id === uid).length, 1);
  assert.equal((await f.completeQuiz(uid, 8)).response.status, 200);
  assert.deepEqual(await f.pending(uid), []);
});

test('an early alarm cannot shorten a new join verification period', { timeout: 15000 }, async t => {
  const f = await fixture(t); const uid = 116; await f.join(uid);
  await f.completeQuiz(uid, 8); await f.join(uid);
  const before = await f.state(uid);
  assert.equal((await f.earlyAlarm(uid)).status, 200);
  const after = await f.state(uid);
  assert(!f.calls.some(c => c.method === 'banChatMember' && c.p.user_id === uid));
  assert.equal(after.values.watch.deadline_ms, before.values.watch.deadline_ms);
  assert.equal(after.alarm, before.values.watch.deadline_ms);
});

test('repeated timeout failures retain a scheduled retry beyond six attempts', { timeout: 15000 }, async t => {
  const f = await fixture(t); const uid = 117; await f.join(uid); f.fail('getChatMember', 8);
  for (let i = 0; i < 8; i++) {
    const response = await f.alarm(uid);
    assert(response.status >= 500);
    assert((await f.state(uid)).alarm !== null);
    assert.deepEqual(await f.pending(uid), [group]);
  }
  await f.restart(uid);
  assert.equal((await f.alarm(uid)).status, 200);
  assert.equal(f.members.get(uid).status, 'kicked');
});

test('long-delayed ban retry cannot accidentally request a permanent Telegram ban', { timeout: 15000 }, async t => {
  const f = await fixture(t); const uid = 118; await f.join(uid);
  await f.prepareFinalStep(uid, 4);
  const finalWrong = f.stepUpdate(uid, false);
  f.fail('banChatMember');
  assert((await f.post(finalWrong)).status >= 500);
  await f.expireBan(uid); await f.restart(uid);
  assert.equal((await f.alarm(uid)).status, 200);
  const ban = f.calls.filter(c => c.method === 'banChatMember' && c.p.user_id === uid).at(-1);
  const remaining = ban.p.until_date - Math.floor(Date.now() / 1000);
  assert(remaining > 6 * 24 * 3600 && remaining <= 7 * 24 * 3600 + 5);
});

test('only recent verified pre-AI records receive one watch anchored to the original join', { timeout: 15000 }, async t => {
  const f = await fixture(t, { SPAM_CHECK_MESSAGE_LIMIT: '2', SPAM_WATCH_TTL_SECS: '3600' });
  const date = Math.floor(Date.now() / 1000) - 600;
  const membership_join = { date, update_id: 123 };
  const send = async uid => {
    assert.equal((await f.post(f.message(uid, '会斗音吧，会手机，会来㊣!', group))).status, 200);
    await f.drainBackground();
  };
  await f.seedWatch(401, { membership_join });
  await send(401);
  const slot = (await f.state(401)).values.watch.spam_watch;
  assert.equal(slot.expires_at_ms, (date + 3600) * 1000);
  assert.equal(slot.checked_count, 1);
  await f.restart(401);
  await send(401);
  await send(401);
  await f.restart(401);
  await send(401);
  assert.equal(f.aiCalls.length, 2);

  // The old message-based join path has only a verification deadline.
  await f.seedWatch(402, { deadline_ms: date * 1000 + 120000 });
  await send(402);
  assert.equal((await f.state(402)).values.watch.spam_watch.expires_at_ms, slot.expires_at_ms);
  assert.equal(f.aiCalls.length, 3);

  await f.seedWatch(403, { membership_join, spam_watch: null });
  await f.seedWatch(404, { membership_join: { ...membership_join, date: date - 3600 } });
  await f.seedWatch(405, {});
  await f.seedWatch(406, { membership_join, decision: 'Pending' });
  await f.seedWatch(407, { membership_join: { ...membership_join, date: date + 3600 } });
  for (const uid of [403, 404, 405, 406, 407]) await send(uid);
  await f.restart(404);
  await send(404);
  assert.equal(f.aiCalls.length, 3);
});

test('spam check inspects only newly verified members first N messages, handles captions, skips old users/stickers/emojis/expired', { timeout: 15000 }, async t => {
  const f = await fixture(t, { SPAM_CHECK_MESSAGE_LIMIT: '3', SPAM_ACTION: 'delete' });

  // Old member (never verified) sends blatant spam -> zero AI calls and zero deletions
  assert.equal((await f.post(f.message(301, '加VX买币稳赚不赔', group))).status, 200);
  await f.drainBackground();
  assert.equal(f.aiCalls.length, 0);

  // Newly verified member
  await f.join(302);
  assert.equal((await f.completeQuiz(302, 8)).response.status, 200);

  // Pure emoji and sticker messages do not call AI and do not consume quota
  assert.equal((await f.post(f.message(302, '👍👍😂🎉', group))).status, 200);
  assert.equal((await f.post(f.stickerMessage(302, group))).status, 200);
  await f.drainBackground();
  assert.equal(f.aiCalls.length, 0);

  // First 3 meaningful messages (text + caption + text) trigger AI
  assert.equal((await f.post(f.message(302, '大家好，刚进群请多关照', group))).status, 200);
  assert.equal((await f.post(f.captionMessage(302, '发一张截图请教一下', group))).status, 200);
  assert.equal((await f.post(f.message(302, '谢谢大家解答', group))).status, 200);
  await f.drainBackground();
  assert.equal(f.aiCalls.length, 3);
  assert.equal(f.aiCalls[0].model, '@cf/meta/llama-3.1-8b-instruct-fp8-fast');
  assert(f.aiCalls[1].input.messages[1].content.includes('message_caption'));

  // 4th message exceeds limit -> skipped with zero AI calls and watch state removed
  f.setAiHandler(async () => ({
    body: { response: JSON.stringify({ is_spam: true, spam_probability: 0.99, reason: 'ad' }) },
  }));
  assert.equal((await f.post(f.message(302, '第四条消息就算像广告也不再查', group))).status, 200);
  await f.drainBackground();
  assert.equal(f.aiCalls.length, 3);
  assert.equal((await f.state(302)).values.watch.spam_watch ?? null, null);

  // TTL-expired watch is skipped and cleared
  await f.join(303);
  assert.equal((await f.completeQuiz(303, 8)).response.status, 200);
  await f.expireSpamWatch(303);
  assert.equal((await f.post(f.message(303, 'TTL 过期后的消息', group))).status, 200);
  await f.drainBackground();
  assert.equal(f.aiCalls.length, 3);
  assert.equal((await f.state(303)).values.watch.spam_watch ?? null, null);
});

test('edited_message catches benign messages edited into spam including on the Nth message', { timeout: 15000 }, async t => {
  const f = await fixture(t, { SPAM_CHECK_MESSAGE_LIMIT: '2', SPAM_ACTION: 'delete' });
  await f.join(304);
  assert.equal((await f.completeQuiz(304, 8)).response.status, 200);

  f.setAiHandler(async payload => {
    const content = payload.input.messages[1].content;
    const isSpam = content.includes('刷单') || content.includes('空投');
    return {
      body: {
        response: JSON.stringify({
          is_spam: isSpam,
          spam_probability: isSpam ? 0.96 : 0.05,
          reason: isSpam ? 'edited spam ad' : 'benign',
        }),
      },
    };
  });

  const msg1 = f.message(304, '第一条正常消息', group);
  const msg2 = f.captionMessage(304, '第二条正常图片说明', group);
  assert.equal((await f.post(msg1)).status, 200);
  assert.equal((await f.post(msg2)).status, 200);
  await f.drainBackground();
  assert.equal(f.aiCalls.length, 2);
  assert(!f.calls.some(c => c.method === 'deleteMessage' && c.p.message_id === msg2.message.message_id));

  // Edit the 2nd message caption into spam
  assert.equal((await f.post(f.editedCaptionMessage(304, '限时福利免费领空投加TG', msg2.message.message_id, group))).status, 200);
  // Edit the 1st message text into spam
  assert.equal((await f.post(f.editedMessage(304, '兼职刷单日结500加VX', msg1.message.message_id, group))).status, 200);
  await f.drainBackground();
  assert.equal(f.aiCalls.length, 4);
  assert(f.aiCalls[2].input.messages[1].content.includes('edited_caption'));
  assert(f.aiCalls[3].input.messages[1].content.includes('edited_text'));
  assert(f.calls.some(c => c.method === 'deleteMessage' && c.p.chat_id === group && c.p.message_id === msg2.message.message_id));
  assert(f.calls.some(c => c.method === 'deleteMessage' && c.p.chat_id === group && c.p.message_id === msg1.message.message_id));
});

test('SPAM_ACTION modes log, delete, mute, and ban execute the expected Telegram APIs', { timeout: 15000 }, async t => {
  const spamResponse = async () => ({
    body: { response: JSON.stringify({ is_spam: true, spam_probability: 0.95, reason: 'crypto scam' }) },
  });

  // 1. log (shadow mode)
  {
    const f = await fixture(t, { SPAM_ACTION: 'log' });
    f.setAiHandler(spamResponse);
    await f.join(311);
    assert.equal((await f.completeQuiz(311, 8)).response.status, 200);
    const beforeCalls = f.calls.length;
    const msg = f.message(311, '买U加飞机号', group);
    assert.equal((await f.post(msg)).status, 200);
    await f.drainBackground();
    assert.equal(f.aiCalls.length, 1);
    assert.equal(f.calls.length, beforeCalls, 'log mode must not call any Telegram moderation API');
  }

  // 2. delete
  {
    const f = await fixture(t, { SPAM_ACTION: 'delete' });
    f.setAiHandler(spamResponse);
    await f.join(312);
    assert.equal((await f.completeQuiz(312, 8)).response.status, 200);
    const beforeCalls = f.calls.length;
    const msg = f.message(312, '买U加飞机号', group);
    assert.equal((await f.post(msg)).status, 200);
    await f.drainBackground();
    const after = f.calls.slice(beforeCalls);
    assert.deepEqual(after.map(c => c.method), ['deleteMessage']);
    assert.equal(after[0].p.message_id, msg.message.message_id);
  }

  // 3. mute / delete_and_restrict
  {
    const f = await fixture(t, { SPAM_ACTION: 'delete_and_restrict', SPAM_MUTE_DURATION_SECS: '7200' });
    f.setAiHandler(spamResponse);
    await f.join(313);
    assert.equal((await f.completeQuiz(313, 8)).response.status, 200);
    const beforeCalls = f.calls.length;
    const msg = f.message(313, '买U加飞机号', group);
    assert.equal((await f.post(msg)).status, 200);
    await f.drainBackground();
    const after = f.calls.slice(beforeCalls);
    assert.deepEqual(after.map(c => c.method), ['deleteMessage', 'restrictChatMember']);
    assert.equal(after[0].p.message_id, msg.message.message_id);
    assert.equal(after[1].p.user_id, 313);
    assert(Object.values(after[1].p.permissions).every(v => v === false));
    const muteRemaining = after[1].p.until_date - Math.floor(Date.now() / 1000);
    assert(muteRemaining > 7100 && muteRemaining <= 7210, `expected ~7200s mute, got ${muteRemaining}`);
  }

  // 4. ban / delete_and_ban
  {
    const f = await fixture(t, { SPAM_ACTION: 'delete_and_ban', SPAM_BAN_DURATION_SECS: '604800' });
    f.setAiHandler(spamResponse);
    await f.join(314);
    assert.equal((await f.completeQuiz(314, 8)).response.status, 200);
    const beforeCalls = f.calls.length;
    const msg = f.message(314, '买U加飞机号', group);
    assert.equal((await f.post(msg)).status, 200);
    await f.drainBackground();
    const after = f.calls.slice(beforeCalls);
    assert.deepEqual(after.map(c => c.method), ['deleteMessage', 'banChatMember']);
    assert.equal(after[0].p.message_id, msg.message.message_id);
    assert.equal(after[1].p.user_id, 314);
    const banRemaining = after[1].p.until_date - Math.floor(Date.now() / 1000);
    assert(banRemaining > 6 * 24 * 3600 && banRemaining <= 7 * 24 * 3600 + 10);
  }
});

test('low confidence does not trigger action and SPAM_CHECK_ENABLED=false disables checks', { timeout: 15000 }, async t => {
  const f = await fixture(t, { SPAM_ACTION: 'ban', SPAM_CONFIDENCE_THRESHOLD: '0.85' });
  await f.join(321);
  assert.equal((await f.completeQuiz(321, 8)).response.status, 200);
  const beforeCalls = f.calls.length;

  f.setAiHandler(async () => ({
    body: { response: JSON.stringify({ is_spam: true, spam_probability: 0.84, reason: 'borderline' }) },
  }));
  assert.equal((await f.post(f.message(321, '看起来有点像广告但置信度不够', group))).status, 200);
  await f.drainBackground();
  assert.equal(f.aiCalls.length, 1);
  assert.equal(f.calls.length, beforeCalls, 'below-threshold verdict must not act');

  // Disabled switch skips AI completely
  const fDisabled = await fixture(t, { SPAM_CHECK_ENABLED: 'false', SPAM_ACTION: 'ban' });
  fDisabled.setAiHandler(async () => ({
    body: { response: JSON.stringify({ is_spam: true, spam_probability: 1.0, reason: 'spam' }) },
  }));
  await fDisabled.join(322);
  assert.equal((await fDisabled.completeQuiz(322, 8)).response.status, 200);
  assert.equal((await fDisabled.post(fDisabled.message(322, '广告消息', group))).status, 200);
  await fDisabled.drainBackground();
  assert.equal(fDisabled.aiCalls.length, 0);
});

test('AI errors, invalid outputs, and missing AI binding fail open while webhook stays non-blocking via wait_until', { timeout: 15000 }, async t => {
  // 1. Missing AI binding fails open
  {
    const f = await fixture(t, { AUDIT_OMIT_AI: 'true', SPAM_ACTION: 'ban' });
    await f.join(331);
    assert.equal((await f.completeQuiz(331, 8)).response.status, 200);
    const before = f.calls.length;
    assert.equal((await f.post(f.message(331, '没有AI绑定时放行', group))).status, 200);
    await f.drainBackground();
    assert.equal(f.calls.length, before);
  }

  // 2. Workers AI error and malformed JSON output fail open
  {
    const f = await fixture(t, { SPAM_ACTION: 'ban' });
    await f.join(332);
    assert.equal((await f.completeQuiz(332, 8)).response.status, 200);
    const before = f.calls.length;

    f.setAiHandler(async () => ({ status: 500, body: 'Workers AI quota exceeded' }));
    assert.equal((await f.post(f.message(332, '触发AI报错的消息', group))).status, 200);
    await f.drainBackground();

    f.setAiHandler(async () => ({ body: { response: 'Sorry, I cannot classify this message.' } }));
    assert.equal((await f.post(f.message(332, '触发非JSON输出的消息', group))).status, 200);
    await f.drainBackground();
    assert.equal(f.aiCalls.length, 2);
    assert.equal(f.calls.length, before, 'AI failures and invalid JSON must fail open');
  }

  // 3. Non-blocking webhook via ctx.wait_until: 200 OK returns while AI is still running
  {
    const f = await fixture(t, { SPAM_ACTION: 'delete' });
    await f.join(333);
    assert.equal((await f.completeQuiz(333, 8)).response.status, 200);

    const started = latch();
    const release = latch();
    t.after(() => release.resolve());
    f.setAiHandler(async () => {
      started.resolve();
      await release.promise;
      return {
        body: { response: JSON.stringify({ is_spam: true, spam_probability: 0.99, reason: 'delayed ad' }) },
      };
    });

    const msg = f.message(333, '测试异步不阻塞Webhook的广告', group);
    const webhookRes = await f.post(msg);
    assert.equal(webhookRes.status, 200);
    await started.promise;
    // Webhook already returned 200 OK while AI call is still pending!
    assert(!f.calls.some(c => c.method === 'deleteMessage' && c.p.message_id === msg.message.message_id));

    release.resolve();
    await f.drainBackground();
    assert(f.calls.some(c => c.method === 'deleteMessage' && c.p.message_id === msg.message.message_id));
  }
});
