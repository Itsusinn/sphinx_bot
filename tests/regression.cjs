const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const { test } = require('node:test');
const { Miniflare, Response, Log, LogLevel } = require('miniflare');

const build = process.env.SPHINX_TEST_BUILD;
if (!build) throw new Error('Run npm test to build the isolated public question fixture.');
fs.writeFileSync(path.join(build, 'audit.mjs'), `
import main, { AuthHub as Hub, UserWatchDO as Watch } from './index.js';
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
export default main;
`);
const secret = 'local-regression-secret';
const group = -1001;
const user = id => ({ id, is_bot: false, first_name: 'Regression' });
const chat = id => ({ id, type: id > 0 ? 'private' : 'supergroup' });
const json = body => new Response(JSON.stringify(body), { headers: { 'content-type': 'application/json' } });
const latch = () => {
  let resolve;
  const promise = new Promise(r => { resolve = r; });
  return { promise, resolve };
};

async function fixture(t, overrides = {}) {
  const calls = [], members = new Map(), failures = new Map(), holds = [];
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
      USER_WATCH_DO: { className: 'UserWatchDO', useSQLite: true },
    },
    // Every outbound request is intercepted. No real Telegram endpoint is contacted.
    outboundService: async req => {
      assert.equal(new URL(req.url).hostname, 'api.telegram.org');
      const method = new URL(req.url).pathname.split('/').pop();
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
      if (method === 'sendMessage') result = { message_id: ++sequence, date: 1, chat: chat(p.chat_id), text: p.text };
      return json({ ok: true, result });
    },
  });
  t.after(() => { for (const h of holds) h.release.resolve(); return mf.dispose(); });
  const post = (update, headers = { 'X-Telegram-Bot-Api-Secret-Token': secret }) => mf.dispatchFetch('https://test.invalid/', {
    method: 'POST', headers, body: JSON.stringify(update),
  });
  const message = (uid, text, cid = uid) => ({ update_id: ++sequence, message: {
    message_id: ++sequence, date: 1, chat: chat(cid), from: user(uid), text,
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
  const answerUpdate = (uid, option = 1) => ({ update_id: ++sequence, callback_query: {
    id: String(++sequence), from: user(uid), data: `answer:${group}:0:${option}`,
  } });
  async function watch(uid) {
    const ns = await mf.getDurableObjectNamespace('USER_WATCH_DO');
    return ns.get(ns.idFromName(`watch_${group}_${uid}`));
  }
  return {
    mf, calls, members, post, message, joinUpdate, memberUpdate, answerUpdate,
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
    answer(uid, option = 1) { return post(answerUpdate(uid, option)); },
    async alarm(uid) { return (await watch(uid)).fetch('https://do/audit-alarm?due=true'); },
    async earlyAlarm(uid) { return (await watch(uid)).fetch('https://do/audit-alarm'); },
    async state(uid) { return (await (await watch(uid)).fetch('https://do/audit-state')).json(); },
    async restart(uid) { return (await watch(uid)).fetch('https://do/audit-restart'); },
    async expireBan(uid) { return (await watch(uid)).fetch('https://do/audit-expire-ban'); },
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
}

test('membership-only joins require verification once and stale redelivery cannot replace a later join', { timeout: 15000 }, async t => {
  const f = await fixture(t, { JOIN_UPDATE_SOURCE: 'chat_member' });
  const uid = 120;
  f.members.set(uid, { status: 'member', tag: '' });
  const first = f.memberUpdate(uid);
  first.chat_member.via_join_request = true;
  assert.equal((await f.post(first)).status, 200);
  assert.equal(f.members.get(uid).tag, 'suspending');
  assert.deepEqual(await f.pending(uid), [group]);

  assert.equal((await f.answer(uid)).status, 200);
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
  const update = f.answerUpdate(101, 0);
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
  assert.equal((await f.answer(104)).status, 200);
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
  const grant = f.hold('restrictChatMember', p => p.user_id === uid && p.permissions.can_send_messages);
  const answer = f.answer(uid);
  await grant.started.promise;
  const alarm = f.alarm(uid);
  const wrong = f.answer(uid, 0);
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
  const lookup = f.hold('getChatMember', p => p.user_id === uid);
  const alarm = f.alarm(uid);
  await lookup.started.promise;
  const answer = f.answer(uid);
  try {
    await new Promise(resolve => setTimeout(resolve, 100));
  } finally { lookup.release.resolve(); }
  await Promise.all([alarm, answer]);
  assert.equal(f.members.get(uid).status, 'kicked');
  assert(!f.calls.some(c => c.method === 'restrictChatMember' && c.p.user_id === uid && c.p.permissions.can_send_messages));
  assert(!f.calls.some(c => c.method === 'answerCallbackQuery' && c.p.text?.includes('回答正确')));
});

test('cleanup failure resumes without reversing or reapplying successful verification', { timeout: 15000 }, async t => {
  const f = await fixture(t); const uid = 108; await f.join(uid);
  await f.failAuth('remove_pending');
  assert((await f.answer(uid)).status >= 500);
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
  assert.equal((await f.answer(first)).status, 200);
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
  f.fail('setChatMemberTag');
  assert((await f.answer(uid)).status >= 500);
  await f.answer(uid, 0);
  assert.equal((await f.alarm(uid)).status, 200);
  assert(!f.calls.some(c => c.method === 'banChatMember' && c.p.user_id === uid));
  assert.equal(f.members.get(uid).tag, '');
  assert.deepEqual(await f.pending(uid), []);
});

test('failed ban decision survives a new Rust Durable Object instance', { timeout: 15000 }, async t => {
  const f = await fixture(t); const uid = 113; await f.join(uid);
  f.fail('banChatMember');
  assert((await f.answer(uid, 0)).status >= 500);
  await f.restart(uid);
  await f.answer(uid, 1);
  assert.equal((await f.alarm(uid)).status, 200);
  assert.equal(f.members.get(uid).status, 'kicked');
  assert(!f.calls.some(c => c.method === 'restrictChatMember' && c.p.user_id === uid && c.p.permissions.can_send_messages));
});

test('legacy pending watches remain verifiable after the state migration', { timeout: 15000 }, async t => {
  const f = await fixture(t); const uid = 114; await f.seedLegacy(uid);
  assert.equal((await f.answer(uid)).status, 200);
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
  assert.equal((await f.answer(uid)).status, 200);
  assert.deepEqual(await f.pending(uid), []);
});

test('an early alarm cannot shorten a new join verification period', { timeout: 15000 }, async t => {
  const f = await fixture(t); const uid = 116; await f.join(uid);
  await f.answer(uid); await f.join(uid);
  const before = await f.state(uid);
  assert.equal((await f.earlyAlarm(uid)).status, 200);
  const after = await f.state(uid);
  assert(!f.calls.some(c => c.method === 'banChatMember' && c.p.user_id === uid));
  assert.equal(after.values.watch.deadline_ms, before.values.watch.deadline_ms);
  assert(after.alarm >= before.values.watch.deadline_ms);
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
  const f = await fixture(t); const uid = 118; await f.join(uid); f.fail('banChatMember');
  assert((await f.answer(uid, 0)).status >= 500);
  await f.expireBan(uid); await f.restart(uid);
  assert.equal((await f.alarm(uid)).status, 200);
  const ban = f.calls.filter(c => c.method === 'banChatMember' && c.p.user_id === uid).at(-1);
  const remaining = ban.p.until_date - Math.floor(Date.now() / 1000);
  assert(remaining > 6 * 24 * 3600 && remaining <= 7 * 24 * 3600 + 5);
});
