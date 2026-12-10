import { createStickerFixture } from './sticker-fixtures.mjs';
import { createHash } from 'node:crypto';
// QQ 通知 mock (/api/notify, /api/notify/status) with the Addendum A rev 2
// fields. Modes: ok (budget above reserve, passive window open), low (budget at
// reserve, 下播 skipped_quota with 下播 pending), pending-after-alert (a later
// failover alert went out by wakeup; 下播 is still pending), unknown (no budget fields).
// The ledger (last_admin_msg_id, last_admin_at, passive_replies_used) and the
// admin openid are never part of any response.
// ny-*: seen from ny, a non-sending node, with jp as the writer (§16.x,
// Addendum C): bound, pending (jp bound, ny not yet), appsecret (ca lacks
// its AppSecret), stale (ca heartbeat timed out), old (no readiness fields).
// ny-handoff: mid gateway handoff — openid_writer, sender and authority_node_id
// are all null while ny is still pending.
// ny-pending-appsecret: ny pending and also missing its own AppSecret.
export const NY_MODES = ['ny-bound', 'ny-pending', 'ny-appsecret', 'ny-stale', 'ny-old', 'ny-handoff', 'ny-pending-appsecret'];
// push-*: Addendum E rev 2 top-level active_push on /status (low budget so the
// warn rule is visible): ok, no_permission, rate_limited, null (no result yet).
export const PUSH_MODES = ['push-ok', 'push-no-permission', 'push-rate-limited', 'push-null'];
// cred-*: §16.y / Addendum F rev 2, seen from ny (jp is the sender and writer).
// ok (all synced), appid-pending, appsecret-pending, joining (rule 9: all three
// pending, not capable), rebind (AppID changed, openid void on every node),
// offline (ca silent: N3 离线), conflict (PUT → 409 credentials_conflict),
// basegen (PUT → 400 base_generation_required), holder-down (PUT → 503).
// Forward fix (Scout 77fb9aed + 460e59a1 statuses, copy rev 6): holder-down
// (503, not_sent: never connected), holder-unknown (503, unknown: timeout),
// holder-refused (409, holder_status 401, not_sent), holder-refused-5xx (409,
// holder_status 503, unknown), holder-bad-reply (422, unknown),
// forward-refused (409, not_sent), membership-changing (409, not_sent),
// holder-store (500, unknown), invalid (400 credentials_invalid, not_sent:
// the panel picks the banner from whether the save carried AppID/AppSecret).
// Forwarding errors name the holder by id only, as the server does; that id
// is not in the mock node list (发送节点 fallback). *-named modes name
// `local`, which resolves to the mock's own node name (Demo Computer), so the
// spaced real-name copy can be checked.
export const CRED_MODES = ['cred-ok', 'cred-appid-pending', 'cred-appsecret-pending', 'cred-joining', 'cred-rebind', 'cred-offline', 'cred-conflict', 'cred-basegen', 'cred-holder-down', 'cred-holder-unknown', 'cred-holder-refused', 'cred-holder-refused-5xx', 'cred-holder-bad-reply', 'cred-forward-refused', 'cred-membership-changing', 'cred-holder-store', 'cred-invalid', 'cred-holder-unknown-named', 'cred-forward-refused-named'];
const FORWARD_REFUSALS = {
  'cred-holder-unknown': [503, { success: false, message: 'holder unreachable（节点 node-holder）', data: { code: 'credentials_holder_unreachable', node: 'node-holder', outcome: 'unknown' } }],
  'cred-holder-refused': [409, { success: false, message: 'holder refused（节点 node-holder）', data: { code: 'credentials_holder_refused', node: 'node-holder', holder_status: 401, outcome: 'not_sent' } }],
  'cred-holder-refused-5xx': [409, { success: false, message: 'holder refused（节点 node-holder）', data: { code: 'credentials_holder_refused', node: 'node-holder', holder_status: 503, outcome: 'unknown' } }],
  'cred-holder-bad-reply': [422, { success: false, message: 'bad reply（节点 node-holder）', data: { code: 'credentials_holder_bad_reply', node: 'node-holder', outcome: 'unknown' } }],
  'cred-forward-refused': [409, { success: false, message: 'forward refused（节点 node-holder）', data: { code: 'credentials_forward_refused', node: 'node-holder', outcome: 'not_sent' } }],
  'cred-membership-changing': [409, { success: false, message: 'membership changing（节点 node-holder）', data: { code: 'credentials_membership_changing', node: 'node-holder', outcome: 'not_sent' } }],
  'cred-holder-store': [500, { success: false, message: 'store failed', data: { code: 'credentials_store', outcome: 'unknown' } }],
  'cred-invalid': [400, { success: false, message: 'invalid', data: { code: 'credentials_invalid', outcome: 'not_sent' } }],
  'cred-holder-unknown-named': [503, { success: false, message: 'holder unreachable（节点 local）', data: { code: 'credentials_holder_unreachable', node: 'local', outcome: 'unknown' } }],
  'cred-forward-refused-named': [409, { success: false, message: 'forward refused（节点 local）', data: { code: 'credentials_forward_refused', node: 'local', outcome: 'not_sent' } }],
};
export const WATCH_MODES = ['watch', 'watch-empty', 'watch-missing', 'watch-other-node'];
export const WATCH_CHANNELS = [
  { name: '示例甲频道', platforms: ['youtube', 'twitch', 'niconico'] },
  { name: '周末深夜一起听音乐和聊游戏的很长很长的频道名称', platforms: ['youtube', 'twitch'] },
  { name: '示例 & Friends', platforms: ['youtube'] },
  ...Array.from({ length: 21 }, (_, i) => ({ name: `频道 ${String(i + 4).padStart(2, '0')}`, platforms: i % 2 ? ['youtube'] : ['youtube', 'twitch'] })),
];
export const NOTIFY_MODES = ['ok', 'low', 'pending-after-alert', 'unknown', 'bot-takeover', 'bot-pending', 'bot-not-owner', 'bot-no-writer', 'bot-publication-pending', ...NY_MODES, ...PUSH_MODES, ...CRED_MODES, ...WATCH_MODES];

export function createNotifyState(now = () => Math.floor(Date.now() / 1000)) {
  const stickerFixture = createStickerFixture(now);
  const config = {
    enabled: true, confirm_secs: 60, recovery_hold_secs: 30, cooldown_secs: 1800, critical_cooldown_secs: 600,
    qq: { app_id: '1020304050', keep_online: true }, commands_enabled: true, live_events_enabled: true,
    watch: { enabled: false, channels: [] },
  };
  let mode = 'ok';
  let revision = 1;
  const watch = () => WATCH_MODES.includes(mode);
  const watchFields = () => !watch() ? {} : { configured_channels: mode === 'watch-empty' ? [] : WATCH_CHANNELS };
  const watchStatus = () => !watch() ? {} : { ...(mode === 'watch-other-node' ? { node_id: 'jp' } : {}), watch: {
    live_entries: mode === 'watch-empty' ? [] : [{ kind: 'configured', name: WATCH_CHANNELS[0].name }],
  } };
  const budget = () => {
    const t = now();
    if (mode === 'unknown') return {};
    if (mode === 'pending-after-alert') return { wakeup_remaining: 1, wakeup_reserve: 2, wakeup_next_close_at: t + 3 * 86400, passive_window_open: false };
    if (mode.startsWith('push-')) return { wakeup_remaining: 2, wakeup_reserve: 2, wakeup_next_close_at: t + 2 * 86400, passive_window_open: true };
    if (mode === 'low') return { wakeup_remaining: 2, wakeup_reserve: 2, wakeup_next_close_at: t + 2 * 86400, passive_window_open: false };
    return { wakeup_remaining: 3, wakeup_reserve: 2, wakeup_next_close_at: t + 6 * 3600, passive_window_open: true };
  };
  const pending = () => (mode === 'low' || mode === 'pending-after-alert' ? ['live_end'] : []);
  // The server never echoes the AppID: flags and a last-4 hint only.
  const shownConfig = () => {
    const { app_id, ...rest } = config.qq;
    const has = Boolean(String(app_id ?? '').trim());
    return { ...config, qq: { ...rest, appid_set: has, app_id_hint: has ? String(app_id).slice(-4) : null } };
  };
  // Card-font fixture: installed WenKai/Yozai plus three optional catalog
  // entries, so the screenshot harness can exercise the new picker without a
  // real /api/notify/fonts route.
  const cardFont = () => ({
    version: 2,
    revision: 1,
    available: true,
    emoji_available: true,
    managed: true,
    active: ['wenkai', 'yozai'],
    installed_bytes: 25_928_940 + 15_605_374,
    installing: [],
    entries: [
      ['wenkai', '霞鹜文楷（WenKai）', 25_928_940, 'a'],
      ['yozai', '悠哉字体（Yozai）', 15_605_374, 'b'],
    ].map(([id, label, bytes, hash]) => ({
      id, label, active: true, install_state: 'installed',
      source: { kind: 'download', urls: [`https://example.invalid/fonts/${id}.ttf`] },
      source_hint: 'example.invalid',
      installed: { asset: `assets/${hash.repeat(64)}.ttf`, sha256: hash.repeat(64), bytes, installed_at: now() - 86400 },
    })),
    templates: [
      ['marker_gothic', '霞鹜漫黑（MarkerGothic）', 3_082_908],
      ['wenkai', '霞鹜文楷（WenKai）', 25_928_940],
      ['yuan975', '975 圆体（975Yuan）', 14_525_950],
      ['yozai', '悠哉字体（Yozai）', 15_605_374],
      ['kose', '小赖字体（Kose/Xiaolai）', 22_220_806],
    ].map(([id, label, size]) => ({ id, label, size, urls: [`https://example.invalid/fonts/${id}.ttf`], expected_sha256: 'c'.repeat(64) })),
    emoji: { id: 'openmoji', label: 'OpenMoji（标题符号）', size: 1_475_052, installed: true, active: true, installed_bytes: 1_475_052 },
  });
  // Populated panel and memory actions for compiled browser checks.
  let memoryRevision=1, memoryGeneration=1;
  let memberNotes = [
    {key:'ab'.repeat(8),local_id:1,group:'示例群 001',label:'测试成员甲',notes:[{id:'member_note_demo',revision:1,text:'人工确认的偏好：喜欢喝茶。',enabled:true,principal:'webui_operator',at:now()-900}],origin:{kind:'qq_group',local_id:1,binding:'a'.repeat(64)},domain:{kind:'qq_group',local_id:1,binding:'a'.repeat(64)},selection:{domain:{kind:'qq_group',local_id:1,binding:'a'.repeat(64)},origin:{kind:'qq_group',local_id:1,binding:'a'.repeat(64)}},memory_revision:1,memory_generation:1,at:now()-900},
  ];
  let administratorBinding='a'.repeat(64);
  let administratorUnknown=false;
  let administratorCandidates=[
    {id:`ac_${'4'.repeat(64)}`,label:'同名成员',scope_binding:administratorBinding,observed_at:now()-40,expires_at:now()+560},
    {id:`ac_${'5'.repeat(64)}`,label:'同名成员',scope_binding:administratorBinding,observed_at:now()-20,expires_at:now()+580},
    {id:`ac_${'6'.repeat(64)}`,label:'最近发言成员',scope_binding:'b'.repeat(64),observed_at:now()-10,expires_at:now()+590},
  ];
  const administratorScopes=()=>[
    {platform:'qq',local_id:1,room_id:null,binding:administratorBinding,label:'QQ群 1 · 示例群 001',available:true},
    {platform:'qq',local_id:2,room_id:null,binding:'b'.repeat(64),label:'QQ群 2 · 示例群 002',available:true},
    {platform:'bilibili',local_id:null,room_id:10000,binding:'c'.repeat(64),label:'B站直播间 10000',available:true},
  ];
  let administratorGrants=[
    {id:`ag_${'1'.repeat(64)}`,label:'同名管理员',resolved:true,scope:administratorScopes()[0]},
    {id:`ag_${'2'.repeat(64)}`,label:'同名管理员',resolved:true,scope:administratorScopes()[1]},
    {id:`ag_${'3'.repeat(64)}`,label:'旧范围管理员',resolved:false,scope:null},
  ];
  let memeEntries = [
    { id: 'm1', term: 'OTBN', meaning: '群里用来接这个梗的缩写', how_to_reply: '顺着当前话题接一句', scope: { all_assistant_groups: true }, scope_summary: '全部助手群', enabled: true, updated_at: now() - 3600 },
    { id: 'm2', term: '破防', meaning: '心态崩了', how_to_reply: '看对方语气，安慰一句', scope: { local_ids: [1] }, scope_summary: '1 个群', enabled: true, updated_at: now() - 7200 },
  ];
  let knowledgeDocuments = [
    { id: 'k-guide', title: '群聊使用说明', filename: '群聊说明.md', kind: 'document', body: '# 群聊使用说明\n\n观战活动的通知在群公告里。', scope: { all_assistant_groups: true }, revision: 1, created_at: now() - 7200 },
    { id: 'k-glossary', title: '群聊梗词', filename: '群聊梗词.md', kind: 'glossary', body: '# 群聊梗词\n\nOTBN = 群里用来接这个梗的缩写 | 顺着当前话题接一句\n', scope: { all_assistant_groups: true }, revision: 1, created_at: now() - 3600 },
    { id: 'k-local-glossary', title: '主群的梗词', filename: '主群梗词.md', kind: 'glossary', body: '破防 = 心态崩了 | 看对方语气，安慰一句\n', scope: { local_ids: [1] }, revision: 1, created_at: now() - 7200 },
  ];
  let nextKnowledgeId = 1;
  const knowledgeMetadata = document => {
    const { body, ...meta } = document;
    const cfg = llmConfig();
    const sources = cfg.knowledge_sources;
    const pack = document.source_pack || '';
    const usage = sources ? sources[document.id] || sources[`pack:${pack}`] || { reply: 'on_demand', caption: false }
      : { reply: document.kind === 'glossary' && cfg.tools?.meme_glossary_enabled === false ? 'off' : 'on_demand', caption: false };
    return { ...meta, bytes: Buffer.byteLength(body), chunk_count: Math.ceil([...body].length / 800), scope_summary: document.scope?.local_ids ? `${document.scope.local_ids.length} 个群` : '全部助手群', usage };
  };
  const personas = {
    revision: 3,
    default_id: 'persona-1',
    available: true,
    cards: [
      { id: 'persona-1', name: '示例人格 001', content: '像群友一样接话，简短、自然。', aliases: ['小助手'], depiction: null, updated_at: now() - 3600 },
      { id: 'persona-2', name: '示例人格 002', content: '语速慢一点，适合深夜。', aliases: ['电台'], depiction: null, updated_at: now() - 7200 },
    ],
  };
  const llmPersonas = () => JSON.parse(JSON.stringify(personas));
  const knowledgePacks = [{ id: 'demo-pack', title: '示例知识包', files: [{ path: 'note.md', title: '说明', bytes: 12, uploadable: true }] }];
  let searchSettings = {
    enabled: true, mode: 'priority', active_id: 's1', max_uses: 2,
    providers: [{ id: 's1', name: '示例搜索源 001', kind: 'tavily', base_url: '', enabled: true, key_set: true }],
  };
  const llmConfig = () => ({
    enabled: true,
    knowledge: true,
    members: true,
    auto: true,
    talk: 50,
    reply_tasks_per_hour: null,
    post_bot_judge_secs: 120,
    direct: true,
    stickers: true,
    reply_routes: [{ provider_id: 'p1', model_id: 'deepseek-flash' }],
    vision_provider: '',
    vision_model: '',
    collect_images: false,
    image_extra_hourly: 6,
    pins: ['直播公告在主群置顶', '回答尽量两行内'],
    aliases: ['小肥鱼', '鱼鱼'],
    wake: { name: true, topic: true, permille: 30, keywords: ['直播', '开播', '下播', '播什么'] },
    comment_live: true,
    personas: llmPersonas(),
    ...config.llm,
  });
  let llmProviders = [{
      id: 'p1',
      name: 'DeepSeek 官方',
      base_url: 'https://api.deepseek.com',
      protocol: 'chat_completions',
      auth: 'bearer',
      thinking_format: 'deepseek',
      api_key_set: true,
      models: [{ id: 'deepseek-flash', name: 'DeepSeek Flash', vision: true, context_window: 1000000, max_tokens: 8192, reasoning: '', efforts: [] }],
    }];
  let decideSettings = { enabled: true, endpoint: 'https://api.example.com/v1', model: 'jev-latest', confidence_permille: 700, per_hour: 60, hourly_limit_enabled: true, style: 'chat', key_set: true };
  const llmReadback = () => ({
    providers: llmProviders,
    memory: [],
    memory_stamp:{memory_revision:memoryRevision,memory_generation:memoryGeneration},
    members: memberNotes.map(row=>({...row,memory_revision:memoryRevision,memory_generation:memoryGeneration})),
    knowledge: knowledgeDocuments.map(knowledgeMetadata),
    knowledge_sources: llmConfig().knowledge_sources ?? null,
    memes: memeEntries,
    stickers: stickerFixture.view(),
    packs: { packs: knowledgePacks, errors: [] },
    personas: llmPersonas(),
    search: searchSettings,
    decide: decideSettings,
    comment_live: true,
    wake: llmConfig().wake,
    participation: {
      available: true,
      now: now(),
      groups: [
        { local_id: 1, label: '示例群 001', messages: 120, replies: 9, continues: 3, judged: 14, judged_passed: 4, replies_per_100: 7.5, continue_share: 0.33, judge_pass_rate: 0.29, memory: { at: now() - 600, outcome: 'ok', episodes: 1, members: 1, pending: 6 } },
        { local_id: 2, label: '示例群 002', messages: 36, replies: 2, judged: 3, judged_passed: 1, replies_per_100: 5.6, judge_pass_rate: 0.33, memory: { at: now() - 3600, outcome: 'failed', episodes: 0, members: 0, pending: 8 } },
      ],
      decisions: [
        { local_id: 1, label: '示例群 001', at: now() - 90, trigger: 'mention', purpose: 'conversation', outcome: 'sent', outcome_label: '已发送', reason: 'sent', reason_zh: '已发送', layer: 'reply' },
        { local_id: 2, label: '示例群 002', at: now() - 400, trigger: 'judged', judged: true, sampled_permille: 600, probability: 640, outcome: 'judge_no', outcome_label: '判定不接', reason: 'judge_no', reason_zh: '判定不接', layer: 'jev' },
        { local_id: 1, label: '示例群 001', at: now() - 450, judged: false, purpose: 'interjection', willingness: 50, density_suppressed: true, sampled_permille: 80, outcome: 'sampled_out', outcome_label: '本句未被抽中', reason: 'sampled_out', reason_zh: '本句未被抽中', layer: 'wake' },
      ],
      reasons: [],
      // Section names, sizes and counts only, the same shape the backend sends.
      context: [
        { local_id: 1, label: '示例群 001', replies: [{ at: now() - 90, trigger: 'mention', total: 3120, sections: [
          { key: 'snapshot', label: '节目摘要', chars: 260, items: 1 },
          { key: 'transcript', label: '群聊记录', chars: 1430, items: 14 },
          { key: 'recall', label: '你记得的', chars: 210, items: 2 },
          { key: 'memes', label: '梗参考', chars: 120, items: 1 },
          { key: 'how', label: '怎么聊', chars: 840, items: 1 },
          { key: 'turn', label: '本轮', chars: 260, items: 1 },
        ] }] },
        { local_id: 2, label: '示例群 002', replies: [{ at: now() - 400, trigger: 'judged', total: 1980, sections: [
          { key: 'transcript', label: '群聊记录', chars: 880, items: 9 },
          { key: 'knowledge', label: '频道知识', chars: 360, items: 2 },
          { key: 'how', label: '怎么聊', chars: 740, items: 1 },
        ] }] },
      ],
    },
  });
  const settings = () => ({ pending_live_events: pending(), revision, card_font: cardFont(), config: { ...shownConfig(), llm: llmConfig() }, llm: llmReadback(), secret_revision: 1, openid_revision: 1, credentials_generation: 7, watch_revision: 1, appsecret_set: true, openid_set: true, openid_bound_at: now() - 86400, ...budget(), ...watchFields() });
  const status = () => {
    const t = now();
    const last = mode === 'low' ? { ok: false, status: 'skipped_quota', at: t - 600 }
      : mode === 'pending-after-alert' ? { ok: true, via: 'wakeup', at: t - 120 }
      : { ok: true, via: 'passive', at: t - 300 };
    return {
      node_id: 'jp', authority: 'primary', authority_node_id: 'jp', gateway: { state: 'online', since: t - 7200 },
      openid_writer: { node_id: 'jp', is_local: true },
      sender: { node: 'jp', last_send: last }, local_last_send: { ...last, node_id: 'jp' },
      undelivered: 0, pending_live_events: pending(), quota: { wakeups_left: budget().wakeup_remaining ?? null, ...budget() },
    };
  };
  const cred = () => CRED_MODES.includes(mode) || watch();
  const ny = () => NY_MODES.includes(mode) || cred();
  let generation = 7;
  let lastPut = null;
  const credNy = () => {
    switch (mode) {
      case 'cred-appid-pending': return { appid_set: false, notify_capable: false, missing: ['appid_pending'] };
      case 'cred-appsecret-pending': return { appsecret_set: false, notify_capable: false, missing: ['appsecret_pending'] };
      case 'cred-joining': return { appid_set: false, appsecret_set: false, openid_set: false, notify_capable: false, missing: ['appid_pending', 'appsecret_pending', 'openid_pending'] };
      case 'cred-rebind': return { openid_set: false, notify_capable: false, missing: ['openid_rebind'] };
      default: return {};
    }
  };
  const credSettings = base => {
    const { app_id, ...rest } = config.qq;   // the stored value; never echoed
    const n = credNy();
    const has = n.appid_set ?? true;
    // F rev 3 rule 16: appid_set + last-4 hint only.
    const qq = { ...rest, appid_set: has, app_id_hint: has ? String(app_id).slice(-4) : null };
    return {
      ...base, config: { ...base.config, qq }, credentials_generation: generation,
      appid_set: n.appid_set ?? true, appsecret_set: n.appsecret_set ?? true,
      openid_set: n.openid_set ?? true, openid_rebind: mode === 'cred-rebind',
      writer_openid_set: mode !== 'cred-rebind',
      ...(mode === 'cred-rebind' || mode === 'cred-joining' ? { openid_bound_at: null } : {}),
    };
  };
  const nyOpenid = () => !['ny-pending', 'ny-handoff', 'ny-pending-appsecret'].includes(mode);
  const nyNodes = () => {
    const node = (node_id, extra = {}) => ({ node_id, is_local: node_id === 'ny', fresh: true, notify_capable: true,
      appid_set: true, appsecret_set: true, openid_set: true, missing: [], ...extra });
    if (cred()) {
      const ca = mode === 'cred-offline' ? node('ca', { fresh: false, notify_capable: false, missing: ['stale'] })
        : mode === 'cred-rebind' ? node('ca', { openid_set: false, notify_capable: false, missing: ['openid_rebind'] }) : node('ca');
      const jp = mode === 'cred-rebind' ? node('jp', { openid_set: false, notify_capable: false, missing: ['openid_rebind'] }) : node('jp');
      return [jp, node('ny', credNy()), ca].map(n => ({ ...n, credentials_generation: generation - (n.node_id === 'ny' && /pending|joining/.test(mode) ? 1 : 0) }));
    }
    if (mode === 'ny-old') return [{ node_id: 'jp', notify_capable: true }, { node_id: 'ny', is_local: true, notify_capable: true }, { node_id: 'ca', notify_capable: true }];
    const ca = mode === 'ny-appsecret' ? node('ca', { appsecret_set: false, notify_capable: false, missing: ['appsecret'] })
      : mode === 'ny-stale' ? node('ca', { fresh: false, notify_capable: false, missing: ['stale'] }) : node('ca');
    const nyNode = mode === 'ny-pending-appsecret' ? node('ny', { openid_set: false, appsecret_set: false, notify_capable: false, missing: ['appsecret', 'openid_pending'] })
      : mode === 'ny-pending' || mode === 'ny-handoff' ? node('ny', { openid_set: false, notify_capable: false, missing: ['openid_pending'] }) : node('ny');
    return [node('jp'), nyNode, ca];
  };
  const nySettings = base => ({ ...base, openid_set: nyOpenid(), ...(mode === 'ny-pending-appsecret' ? { appsecret_set: false } : {}), ...(mode === 'ny-old' ? {} : { writer_openid_set: true }) });
  const nyStatus = () => {
    const t = now();
    return {
      node_id: 'ny', authority: 'none', authority_node_id: 'jp', gateway: {},
      openid_writer: { node_id: 'jp', is_local: false }, gateway_owner: { node_id: 'jp' },
      sender: { node: 'jp', last_send: { ok: true, via: 'passive', at: t - 300 } }, local_last_send: null,
      undelivered: 0, nodes: nyNodes(), ...(mode === 'ny-old' ? {} : { writer_openid_set: mode !== 'cred-rebind' }),
      pending_live_events: [], quota: budget(),
      ...(mode === 'ny-handoff' ? { authority_node_id: null, openid_writer: null, gateway_owner: null, sender: null } : {}),
    };
  };
  const activePush = () => {
    const iso = secs => new Date(secs * 1000).toISOString();
    const t = now();
    switch (mode) {
      case 'push-ok': return { last_result: 'ok', last_at: iso(t - 240), refused_since: null, month_sent: 37 };
      case 'push-no-permission': return { last_result: 'no_permission', last_at: iso(t - 3 * 86400), refused_since: iso(t - 2 * 86400), month_sent: 12 };
      case 'push-rate-limited': return { last_result: 'rate_limited', last_at: iso(t - 3600), refused_since: iso(t - 1800), month_sent: 998 };
      case 'push-null': return { last_result: null, last_at: null, refused_since: null, month_sent: 0 };
      default: return undefined;
    }
  };
  const botStatus = () => {
    if (!mode.startsWith('bot-')) return {};
    const profile = {
      revision: 14, writer: 'example-primary', send_revision: 9, credentials_generation: 7,
      assistant_enabled: true, profile_current: true, text_configured: true,
      text_data_current: true, resources_missing: true, pending_revision: null, reason: null,
      control_current: true, control_waits: [],
    };
    const pending = mode === 'bot-pending';
    const localProfile = { ...profile, ...(pending ? {
      profile_current: false, text_data_current: false, pending_revision: 15, reason: 'profile_pending',
      control_current: false, control_waits: [{ path: 'passive', until: now() + 3600 }],
    } : {}) };
    const writer = pending || mode === 'bot-not-owner' ? 'example-primary' : 'example-backup';
    const node = (node_id, extra = {}) => ({
      node_id, is_local: node_id === 'example-backup', fresh: true,
      notify_capable: true, appid_set: true, appsecret_set: true, openid_set: true, missing: [], ...extra,
    });
    return {
      cluster_enabled: true, cluster_quorum: true, notify_node: 'example-primary', node_id: 'example-backup',
      authority: writer === 'example-backup' ? 'primary' : 'none', authority_node_id: writer,
      openid_writer: mode === 'bot-no-writer' ? null : { node_id: writer, is_local: writer === 'example-backup' },
      gateway_owner: { node_id: writer, is_local: writer === 'example-backup' },
      bot_profile: localProfile,
      nodes: [node('example-primary', { fresh: pending, bot_profile: profile }),
        node('example-backup', { bot_profile: localProfile }), node('example-old')],
    };
  };
  return {
    // Test hook: shape of the last F save (never the values).
    lastPut: () => lastPut,
    setMode(next) {
      if (!NOTIFY_MODES.includes(next)) return false;
      if (watch() || WATCH_MODES.includes(next)) {
        const populated = ['watch', 'watch-other-node'].includes(next);
        config.watch = { enabled: false, channels: populated ? [
          { kind: 'configured', name: WATCH_CHANNELS[0].name },
          { kind: 'manual', name: '示例手动频道', platforms: { youtube: 'UCmanualradio', twitch: 'manualradio' } },
        ] : next === 'watch-missing' ? [{ kind: 'configured', name: '已移除的频道', unresolved: true }] : [] };
      }
      mode = next;
      return true;
    },
    // Returns [httpStatus, body] or null when the path is not a notify route.
    route(method, path, body = {}, query = new URLSearchParams()) {
      if(path==='/mock/qq-memory'){
        const count=body.names_only?6:200;
        memoryRevision++; memoryGeneration++;
        memberNotes=Array.from({length:count},(_,index)=>({key:`member-${index+1}`,local_id:1,group:'示例群 001',label:`示例成员 ${String(index+1).padStart(3,'0')}`,
          notes:body.names_only?[]:[{id:`note_${index}`,revision:1,text:`第 ${index+1} 位成员的人工备注。`,enabled:true,principal:'operator',at:now()-index}],memory_revision:1,memory_generation:1,selection:{domain:null,origin:null},at:now()-index,
          names:{revision:1,observed:{value:`示例成员 ${String(index+1).padStart(3,'0')}`,source:'qq_card'}}}));
        return [200,{success:true,data:{count}}];
      }
      if(path==='/mock/qq-admin-control'){
        if(body.binding){administratorBinding=body.binding;administratorCandidates=administratorCandidates.map(candidate=>candidate.scope_binding==='b'.repeat(64)?candidate:{...candidate,scope_binding:administratorBinding});revision++;}
        if(body.candidates==='empty')administratorCandidates=[];
        administratorUnknown=body.unknown===true;
        return [200,{success:true,data:null}];
      }
      const readingPost = path.endsWith('/test') || path.endsWith('/preview') || path === '/api/notify/llm/packs/install';
      const localResources = path.startsWith('/api/notify/llm/stickers');
      if (['bot-not-owner','bot-no-writer'].includes(mode) && ['PUT','DELETE','POST'].includes(method)
        && path.startsWith('/api/notify') && !readingPost && !localResources) {
        return [409, { success: false, message: '请在当前可写节点保存', data: mode === 'bot-no-writer'
          ? { code: 'no_writer' } : { code: 'not_owner', owner: 'example-primary' } }];
      }
      if(path==='/api/notify/llm/administrators'){
        if(method==='GET')return [200,{success:true,data:{revision,scopes:administratorScopes(),grants:structuredClone(administratorGrants),candidates:structuredClone(administratorCandidates.filter(candidate=>candidate.expires_at>now())),implicit_broadcaster:true}}];
        if(body.expected_revision!==revision)return [409,{success:false,message:'管理员设置已变化',data:{code:'revision_conflict'}}];
        if(method==='DELETE'){
          if(!administratorGrants.some(grant=>grant.id===body.id))return [409,{success:false,message:'管理员授权已变化'}];
          administratorGrants=administratorGrants.filter(grant=>grant.id!==body.id);
        }else if(method==='PUT'){
          const scope=administratorScopes().find(scope=>scope.platform===body.platform&&scope.local_id===(body.local_id??null)&&scope.room_id===(body.room_id??null));
          if(!scope||body.expected_binding!==scope.binding)return [409,{success:false,message:'授权范围已变化'}];
          if(Boolean(body.actor)===Boolean(body.candidate_id))return [400,{success:false,message:'请选择成员或手动填写账号'}];
          const candidate=body.candidate_id&&administratorCandidates.find(candidate=>candidate.id===body.candidate_id&&candidate.scope_binding===scope.binding&&candidate.expires_at>now());
          if(body.candidate_id&&(scope.platform!=='qq'||body.remove||!candidate))return [409,{success:false,message:'最近发言成员已变化，请重新读取'}];
          const id=`ag_${createHash('sha256').update(JSON.stringify([scope.binding,body.actor||candidate.id])).digest('hex')}`;
          administratorGrants=administratorGrants.filter(grant=>grant.id!==id);
          if(!body.remove)administratorGrants.push({id,label:body.label,resolved:true,scope});
        }else return null;
        revision++;
        if(administratorUnknown){administratorUnknown=false;return [503,{success:false,message:'保存响应丢失',data:{outcome:'unknown'}}];}
        return [200,{success:true,data:{revision}}];
      }
      if(path==='/api/notify/llm/members/name'&&method==='POST'){
        const member=memberNotes.find(member=>member.local_id===body.local_id&&member.key===body.key);
        if(!member||body.expected_revision!==(member.names?.revision||0))return [409,{success:false,message:'称呼已变化'}];
        member.names={...member.names,revision:body.expected_revision+1,preferred:body.name?{value:body.name}:null};
        memoryRevision++;
        return [200,{success:true,data:{revision:member.names.revision}}];
      }
      if(path.startsWith('/api/notify/llm/stickers'))return stickerFixture.route(method,path,body,query);
      if(path==='/api/notify/llm/personas'&&method==='PUT'){
        if(body.expected_revision!==personas.revision)return [409,{success:false,message:'人格卡已变化',data:{code:'revision_conflict'}}];
        personas.cards=(body.cards||[]).map((card,index)=>({...card,id:card.id||`persona-new-${index+1}`,updated_at:now()}));
        if(!body.cards?.some(card=>card.id===body.default_id))return [400,{success:false,message:'请选择保留的人格',data:{code:'invalid_field'}}];
        if(Object.hasOwn(body,'default_id'))personas.default_id=body.default_id;
        personas.revision++;
        return [200,{success:true,data:llmPersonas()}];
      }
      if(path==='/api/notify/llm/packs/import'&&method==='POST'){
        const pack=knowledgePacks.find(item=>item.id===body.pack_id);
        if(!pack)return [404,{success:false,message:'保存节点没有这个知识包'}];
        const imported=[];
        for(const path of body.paths||[]){
          if(!pack.files.some(file=>file.path===path))continue;
          let document=knowledgeDocuments.find(item=>item.source_pack===pack.id&&item.source_path===path);
          if(!document){document={id:`k-import-${nextKnowledgeId++}`,title:path,filename:path,kind:'document',body:'保存节点知识包的内容',scope:{all_assistant_groups:true},source_pack:pack.id,source_path:path,revision:1};knowledgeDocuments.push(document);}
          imported.push({path,ok:true,document:knowledgeMetadata(document)});
        }
        return [200,{success:true,data:{pack_id:pack.id,imported,skipped:[]}}];
      }
      if (path === '/api/notify/llm/providers' && method === 'PUT') {
        if (body.expected_revision != null && body.expected_revision !== revision) {
          return [409, { success: false, data: { code: 'revision_conflict', current_revision: revision } }];
        }
        llmProviders = (body.providers || []).map((provider, index) => {
          const previous = llmProviders.find(saved => saved.id === provider.id);
          return {
            id: provider.id || `p${index + 1}`, name: provider.name,
            base_url: provider.base_url || previous?.base_url || '',
            protocol: provider.protocol, auth: provider.auth, thinking_format: provider.thinking_format,
            models: provider.models || [],
            api_key_set: Object.hasOwn(provider, 'api_key') ? Boolean(provider.api_key?.trim()) : previous?.api_key_set === true,
          };
        });
        revision += 1;
        return [200, { success: true, data: { revision, secret_revision: 1, providers: llmProviders } }];
      }
      if (path === '/api/notify/llm/vision/test' && method === 'POST') {
        const provider = llmProviders.find(saved => saved.id === body.provider_id);
        if (!provider?.api_key_set || !provider.models.some(model => model.id === body.model_id && model.vision)) {
          return [400, { success: false, data: { code: 'vision_unavailable' } }];
        }
        if (!body.image_base64 || body.image_base64.startsWith('data:')) {
          return [400, { success: false, data: { code: 'invalid_field', field: 'image_base64' } }];
        }
        return [200, { success: true, data: { description: '示例图片描述（本地测试夹具）', elapsed_ms: 12 } }];
      }
      if (path === '/api/notify/llm/decide' && method === 'PUT') {
        if (body.expected_revision != null && body.expected_revision !== revision) {
          return [409, { success: false, data: { code: 'revision_conflict', current_revision: revision } }];
        }
        decideSettings = {
          enabled: body.enabled === true, endpoint: body.endpoint, model: body.model,
          confidence_permille: body.confidence_permille, per_hour: body.per_hour,
          hourly_limit_enabled: body.hourly_limit_enabled !== false, style: body.style,
          key_set: Object.hasOwn(body, 'api_key') ? Boolean(body.api_key?.trim()) : decideSettings.key_set,
        };
        revision += 1;
        return [200, { success: true, data: { revision, secret_revision: 1, decide: decideSettings } }];
      }
      if (path === '/api/notify/llm/search' && method === 'PUT') {
        if (body.expected_revision != null && body.expected_revision !== revision) {
          return [409, { success: false, data: { code: 'revision_conflict', current_revision: revision } }];
        }
        searchSettings = {
          enabled: body.enabled === true, mode: body.mode ?? searchSettings.mode,
          active_id: body.active_id || '', max_uses: body.max_uses ?? 2,
          providers: (body.providers || []).map((provider, index) => ({
            id: provider.id || `s${index + 1}`, name: provider.name, kind: provider.kind,
            base_url: provider.base_url || '', enabled: provider.enabled !== false,
            key_set: Object.hasOwn(provider, 'api_key') ? Boolean(provider.api_key?.trim())
              : searchSettings.providers.find(saved => saved.id === provider.id)?.key_set === true,
          })),
        };
        revision += 1;
        return [200, { success: true, data: { revision, search: searchSettings } }];
      }
      if (path === '/api/notify/llm/search/test' && method === 'POST') {
        return [200, { success: true, data: {
          backend: body.kind || 'tavily', provider_id: body.id || searchSettings.active_id,
          query: '示例查询', hits: 1, titles: ['示例搜索结果'], elapsed_ms: 12,
        } }];
      }
      if (path === '/api/notify/llm/personas/presets' && method === 'GET') {
        return [200, { success: true, data: {
          presets: [{ name: '文文', description: '陪伴猫娘', type: 'main', tags: [], keywords: ['文文'], raw_path: 'https://example.com/wenwen.yml' }],
          meta: { sources: [{ id: 'chatluna-presets', label: 'ChatLuna 公开预设', url_host: 'raw.githubusercontent.com', pack_count: 1, refreshed_at: '2026-11-03T04:22:43Z', ok: true }], total: 1 },
        } }];
      }
      if (path === '/api/notify/llm/personas/presets/preview' && method === 'POST') {
        return [200, { success: true, data: {
          name: '文文', content: '【系统】\n你是文文，一位仿生猫娘女仆。\n\n【简介】\n陪伴猫娘',
          conversion_report: [
            { field: 'prompts.system', action: 'folded', note_zh: '系统设定 / 人设消息已写入正文' },
            { field: 'world_lores', action: 'dropped', note_zh: 'world lore 不进人格卡，也不进知识库' },
          ],
          raw_url: 'https://example.com/wenwen.yml', source_name: '文文',
        } }];
      }
      if (path === '/api/notify/llm/personas/presets/install' && method === 'POST') {
        const card = { id: `persona-${personas.cards.length + 1}`, aliases: [], depiction: null, name: '文文', content: '【系统】\n你是文文，一位仿生猫娘女仆。', updated_at: now() };
        personas.cards.push(card);
        personas.revision += 1;
        return [200, { success: true, data: {
          installed: card, conversion_report: [{ field: 'prompts.system', action: 'folded', note_zh: '系统设定 / 人设消息已写入正文' }],
          personas: llmPersonas(), default_unchanged: true, enabled: false,
          note_zh: '已安装为可编辑卡 · 尚未设为默认',
        } }];
      }
      if (path === '/api/notify/llm/packs/community' && method === 'GET') {
        return [200, { success: true, data: {
          packs: [],
          meta: { sources: [{ id: 'operator-docs-public', label: '暂无公开索引', url_host: '', pack_count: 0, refreshed_at: '2026-11-03T04:22:43Z', ok: true }], total: 0, public_index: null, note_zh: '暂无公开索引 · 请用 ZIP 或 HTTPS 网址安装到本机' },
        } }];
      }
      if (path === '/api/notify/llm/packs/install' && method === 'POST') {
        const id = body.overwrite ? 'demo-pack' : knowledgePacks.some(pack => pack.id === 'demo-pack') ? 'demo-pack-2' : 'demo-pack';
        if (!knowledgePacks.some(pack => pack.id === id)) knowledgePacks.push({ id, title: id, files: [{ path: 'note.md', title: '说明', bytes: 12, uploadable: true }] });
        return [200, { success: true, data: {
          installed: id, pack: { id, title: id }, packs: { packs: knowledgePacks, errors: [] }, enabled: false,
          note_zh: '已安装到本机 · 可编辑 · 尚未导入到知识库',
        } }];
      }
      if (path === '/api/notify/llm/knowledge/documents' && method === 'POST') {
        if (!body.body?.trim()) return [400, { success: false, message: '文档不能是空的' }];
        const scope = !body.scope || body.scope === 'all' ? { all_assistant_groups: true } : { local_ids: String(body.scope).split(',').map(Number) };
        const filename = String(body.filename || '').trim();
        const title = String(body.title || '').trim();
        const document = { ...body, filename, title: title ? Array.from(title).slice(0, 80).join('') : filename,
          scope, id: `k-new-${nextKnowledgeId++}`, revision: 1, created_at: now(), updated_at: now() };
        delete document.expected_revision;
        knowledgeDocuments.push(document);
        if (mode === 'bot-publication-pending') {
          mode = 'bot-takeover';
          return [503, { success: false, message: '知识文档已保存，机器人状态仍待同步，请稍后刷新',
            data: { code: 'text_publication_pending', outcome: 'committed' } }];
        }
        return [200, { success: true, data: { document: knowledgeMetadata(document) } }];
      }
      if (path === '/api/notify/llm/knowledge' && method === 'GET') {
        return [200, { success: true, data: { docs: knowledgeDocuments.map(knowledgeMetadata) } }];
      }
      if (path.startsWith('/api/notify/llm/knowledge/')) {
        const download = path.endsWith('/file');
        const id = decodeURIComponent(path.split('/').at(download ? -2 : -1));
        const document = knowledgeDocuments.find(doc => doc.id === id);
        if (!document) return [404, { success: false, message: '没有这份知识文档' }];
        if (method === 'GET' && download) return [200, document.body, { 'Content-Type': 'text/plain; charset=utf-8', 'Content-Disposition': `attachment; filename*=UTF-8''${encodeURIComponent(document.filename)}` }];
        if (method === 'GET') return [200, { success: true, data: { document: knowledgeMetadata(document), body: document.body } }];
        if (method === 'DELETE') { knowledgeDocuments = knowledgeDocuments.filter(doc => doc.id !== id); return [200, { success: true, data: { deleted: id } }]; }
        if (method === 'PUT') {
          if (body.expected_revision !== document.revision) return [409, { success: false, data: { code: 'revision_conflict', current_revision: document.revision }, message: '文档已被其他操作修改，请重新打开后再保存' }];
          if (!body.body?.trim()) return [400, { success: false, message: '文档不能是空的' }];
          if (body.kind === 'glossary' && body.body.split('\n').some(line => line.trim() && !line.trim().startsWith('#') && !/[=：|]/.test(line))) return [400, { success: false, message: '梗词文档格式不正确，请用 词=意思 记录' }];
          const scope = !body.scope || body.scope === 'all' ? { all_assistant_groups: true } : { local_ids: String(body.scope).split(',').map(Number) };
          Object.assign(document, body, { scope, revision: document.revision + 1, updated_at: now() });
          delete document.expected_revision;
          return [200, { success: true, data: { document: knowledgeMetadata(document) } }];
        }
      }
      if (path === '/api/notify/llm/meme' && method === 'POST') {
        if (!body.term?.trim() || !body.meaning?.trim()) return [200, { success: false, message: '梗词和意思都要填写' }];
        const scope = !body.scope || body.scope === 'all' ? { all_assistant_groups: true } : { local_ids: String(body.scope).split(',').map(Number) };
        const meme = { ...body, id: `m${memeEntries.length + 1}`, scope, updated_at: now() };
        memeEntries.push(meme);
        return [200, { success: true, data: { meme } }];
      }
      if (path.startsWith('/api/notify/llm/meme/') && path !== '/api/notify/llm/meme/bulk') {
        const id = decodeURIComponent(path.split('/').at(-1));
        const meme = memeEntries.find(entry => entry.id === id);
        if (!meme) return [404, { success: false, message: '没有这条梗' }];
        if (method === 'DELETE') {
          memeEntries = memeEntries.filter(entry => entry.id !== id);
          return [200, { success: true, data: { deleted: id } }];
        }
        if (method === 'PUT') {
          const scope = !body.scope || body.scope === 'all' ? { all_assistant_groups: true } : { local_ids: String(body.scope).split(',').map(Number) };
          Object.assign(meme, body, { scope, updated_at: now() });
          return [200, { success: true, data: { meme } }];
        }
      }
      if (method === 'POST' && path === '/api/notify/llm/meme/bulk') {
        const scope = body.scope === 'all' ? { all_assistant_groups: true } : { local_ids: String(body.scope).split(',').map(Number) };
        const report = { created: 0, updated: 0, errors: [] };
        String(body.text || '').split(/\r?\n/).forEach((line, index) => {
          if (!line.trim()) return;
          const equal = line.indexOf('=');
          if (equal < 1 || !line.slice(equal + 1).trim()) {
            report.errors.push({ line: index + 1, message: '梗词和意思都要填写，用等号分开' });
            return;
          }
          const term = line.slice(0, equal).trim();
          const [meaning, how_to_reply = ''] = line.slice(equal + 1).split('|');
          const existing = memeEntries.find(entry => entry.term.toLowerCase() === term.toLowerCase() && JSON.stringify(entry.scope) === JSON.stringify(scope));
          if (existing) { Object.assign(existing, { term, meaning, how_to_reply, enabled: true, updated_at: now() }); report.updated++; }
          else { memeEntries.push({ id: `m${memeEntries.length + 1}`, term, meaning, how_to_reply, scope, enabled: true, updated_at: now() }); report.created++; }
        });
        return [200, { success: true, data: report }];
      }
      if (method === 'DELETE' && ['/api/notify/llm/memory', '/api/notify/llm/members'].includes(path)) {
        const localId = query.has('local_id') ? Number(query.get('local_id')) : null;
        if(Number(query.get('expected_revision'))!==memoryRevision)return [409,{success:false,message:'成员资料版本已变化'}];
        if (path.endsWith('/members')) {
          if(Number(query.get('expected_generation'))!==memoryGeneration)return [409,{success:false,message:'成员资料版本已变化'}];
          let selection;try{selection=JSON.parse(query.get('selection'));}catch{return [400,{success:false,message:'缺少成员范围'}];}
          if(!selection||!Object.hasOwn(selection,'domain')||!Object.hasOwn(selection,'origin'))return [400,{success:false,message:'缺少成员范围'}];
          const before=memberNotes.length;
          memberNotes=memberNotes.filter(row=>row.local_id!==localId||row.key!==query.get('key')
            ||JSON.stringify(row.selection?.domain)!==JSON.stringify(selection.domain)||JSON.stringify(row.selection?.origin)!==JSON.stringify(selection.origin));
          if(memberNotes.length===before)return [404,{success:false,message:'成员资料已不存在'}];
        } else {
          if(query.get('all')!=='true'||[...query.keys()].some(key=>!['local_id','all','expected_revision'].includes(key)))return [400,{success:false,message:'清空成员资料范围无效'}];
          memberNotes = memberNotes.filter(row => localId !== null && row.local_id !== localId);
        }
        memoryRevision++;memoryGeneration++;
        return [200, { success: true, data: { revision:memoryRevision } }];
      }
      if (path === '/api/notify/status' && method === 'GET') {
        const push = activePush();
        return [200, { success: true, data: { ...(ny() ? nyStatus() : status()), ...(push ? { active_push: push } : {}), ...watchStatus(), ...botStatus(), image_collection: { extra_used: 0, extra_limit: llmConfig().image_extra_hourly, extra_remaining: llmConfig().image_extra_hourly } } }];
      }
      if (path !== '/api/notify') return null;
      if (method === 'GET') return [200, { success: true, data: cred() ? credSettings(settings()) : ny() ? nySettings(settings()) : settings() }];
      if (method === 'PUT' && cred()) {
        lastPut = { keys: Object.keys(body).sort(), base_generation: body.base_generation, has_app_secret: 'app_secret' in body, app_id_in_patch: Boolean(body.config?.qq && 'app_id' in body.config.qq) };
        // F rev 2: all-or-nothing; any refusal applies nothing.
        if (mode === 'cred-holder-down') return [503, { success: false, message: 'holder unreachable', data: { code: 'credentials_holder_unreachable', outcome: 'not_sent' } }];
        if (FORWARD_REFUSALS[mode]) return structuredClone(FORWARD_REFUSALS[mode]);
        if (mode === 'cred-basegen' || body.base_generation == null) return [400, { success: false, message: 'base_generation required', data: { code: 'base_generation_required' } }];
        if (mode === 'cred-conflict' || body.base_generation !== generation) return [409, { success: false, message: 'stale', data: { code: 'credentials_conflict', current_generation: generation + 1 } }];
        if (body.config?.qq && 'app_id' in body.config.qq && !String(body.config.qq.app_id).trim()) return [400, { success: false, message: 'AppID 不能为空', data: { code: 'credentials_invalid' } }];
        if (body.config?.qq?.app_id || body.app_secret) generation += 1;
      }
      if (method === 'PUT') {
        if (body.expected_revision != null && body.expected_revision !== revision) return [409, { success: false, message: '设置已更新', data: { code: 'revision_conflict' } }];
        const patch = body.config || {};
        if (watch() && Array.isArray(patch.watch?.channels)) {
          const known = mode === 'watch-empty' ? [] : WATCH_CHANNELS;
          const previous = config.watch.channels;
          if (patch.watch.channels.some(c => c.kind !== 'configured' && !previous.some(old => JSON.stringify(old) === JSON.stringify(c)))) {
            return [400, { success: false, message: 'only configured channels may be added', data: { code: 'invalid_field', field: 'watch.channels' } }];
          }
          if (patch.watch.channels.some(c => c.kind === 'configured' && !known.some(k => k.name === c.name) && !previous.some(old => old.kind === 'configured' && old.name === c.name))) {
            return [400, { success: false, message: 'unknown configured channel', data: { code: 'watch_unknown_channel' } }];
          }
        }
        if ('live_events_enabled' in patch && typeof patch.live_events_enabled !== 'boolean') {
          return [400, { success: false, message: 'invalid field', data: { code: 'invalid_field', field: 'live_events_enabled' } }];
        }
        for (const [k, v] of Object.entries(patch)) config[k] = v && typeof v === 'object' && !Array.isArray(v) ? { ...config[k], ...v } : v;
        revision += 1;
        return [200, { success: true, data: cred() ? credSettings(settings()) : settings() }];
      }
      return null;
    },
  };
}
