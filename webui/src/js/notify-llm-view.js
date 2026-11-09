// 群助手面板的纯函数层：把 GET 响应变成视图、把表单变成 patch、人格卡的校验与
// 保存。这里不持有模块状态，也不碰 DOM —— 可以单独 import 来测。
import { putJson } from './api.js';
import { botProfileWriteError } from './notify-state.js';
import { normalizeStickerGallery } from './notify-llm-sticker-view.js';
import { sharedEdit } from './notify-shared.js';
import { normalizeImageGeneration, imageGenerationPatch, imageGenerationMatches, imageGenerationIssues } from './notify-image-generation.js';

export const LLM_MAX_PROVIDERS = 8;
export const LLM_MAX_MODELS = 8;
export const LLM_MAX_MODEL_ROUTES = 8;
export const LLM_MAX_EFFORTS = 8;
export const LLM_MAX_PINS = 8;
export const LLM_MAX_ALIASES = 8;
export const LLM_ALIAS_MAX_CHARS = 12;
export const LLM_MAX_PIN_BYTES = 2048;
export const LLM_MAX_PERSONAS = 20;
export const LLM_PERSONA_NAME_MAX = 40;
export const LLM_PERSONA_CONTENT_MAX = 4096;
export const PERSONA_BUILTIN_FALLBACK = { name: '内置卡：大肥鱼', content: '' };
export const PERSONA_PATH = '/api/notify/llm/personas';
export const LLM_PICKER_PATH = '/api/notify/llm/providers/models';
export const LLM_SEARCH_PATH = '/api/notify/llm/search';
export const LLM_SEARCH_TEST_PATH = '/api/notify/llm/search/test';
export const LLM_SEARCH_MAX_USES = 3;
export const LLM_SEARCH_MIN_USES = 1;
export const LLM_SEARCH_DEFAULT_USES = 2;
/** 开播通知为那句评论最多等多久。0 表示从不等待，120 是后端也认的上限。 */
export const LLM_COMMENT_GRACE_DEFAULT = 30;
export const LLM_COMMENT_GRACE_MIN = 0;
export const LLM_COMMENT_GRACE_MAX = 120;
export const LLM_DECIDE_PATH = '/api/notify/llm/decide';
export const LLM_UNMUTE_PATH = '/api/notify/llm/unmute';
export const LLM_DECIDE_TEST_PATH = '/api/notify/llm/decide/test';
/** §the judge speaks either TypeSafe's typed object or plain chat completions. */
export const LLM_DECIDE_STYLES = [
  { id: 'chat', label: 'OpenAI 兼容（/chat/completions）' },
  { id: 'typesafe', label: 'TypeSafe / Jev（类型化判定）' },
];
export const LLM_DECIDE_DEFAULT_MODEL = 'jev-latest';
export const LLM_DECIDE_DEFAULT_CONFIDENCE = 700;
export const LLM_DECIDE_DEFAULT_PER_HOUR = 60;
export const LLM_DECIDE_MIN_CONFIDENCE = 0;
export const LLM_DECIDE_MAX_CONFIDENCE = 1000;
export const LLM_DECIDE_MIN_PER_HOUR = 1;
export const LLM_DECIDE_MAX_PER_HOUR = 600;
export const WAKE_MAX_KEYWORDS = 12;
export const WAKE_KEYWORD_MAX_CHARS = 16;
export const WAKE_MAX_PERMILLE = 200;
export const WAKE_DEFAULT_KEYWORDS = Object.freeze(['直播', '开播', '下播', '播什么', '几点开', '在看什么']);
export const WAKE_DEFAULT = Object.freeze({ name: true, topic: false, permille: 0, keywords: WAKE_DEFAULT_KEYWORDS });

// 值必须和 src/notify/config.rs 的 SearchKind serde 表示一致（无 Off）。
export const LLM_SEARCH_KINDS = ['bing', 'duckduckgo', 'tavily', 'brave', 'bocha', 'exa', 'serper'];
export const LLM_SEARCH_KIND_LABELS = {
  bing: 'Bing',
  duckduckgo: 'DuckDuckGo',
  tavily: 'Tavily',
  brave: 'Brave',
  bocha: '博查',
  exa: 'Exa',
  serper: 'Serper',
};
export const LLM_SEARCH_FREE_KINDS = Object.freeze(['bing', 'duckduckgo']);
export const LLM_SEARCH_PRIORITY_HELP = '列表顺序是优先级。优先使用选中的就绪源；未就绪时从首个就绪源开始。仅当网络失败或服务端 5xx 时向下换源，空结果或 4xx 不切换。不会合并多个源的结果。';
export const LLM_SEARCH_AGGREGATE_HELP = '优先使用选中的就绪源，再按列表顺序选另一家，最多两源并行，共用 8 秒时限。合并去重并保留来源，一家失败仍可用另一家的结果。优先源未就绪时从首个就绪源开始，剩余次数不足时只查优先源。';
export const LLM_SEARCH_ROLE_PRIOR_TITLE = '本次不回绕';
export const LLM_SEARCH_ROLE_STANDBY_TITLE = '当前源不可达时按优先级换到此源';
export const LLM_MAX_SEARCH_PROVIDERS = 8;
export const LLM_KNOWLEDGE_PATH = '/api/notify/llm/knowledge';
export const LLM_KNOWLEDGE_MAX_BYTES = 512 * 1024;
export const LLM_KNOWLEDGE_REJECT = '只接受 .md / .txt，且不超过 512 KiB。';
export const LLM_KNOWLEDGE_EMPTY = '还没有上传的文档。';
export const LLM_KNOWLEDGE_DELETE_CONFIRM = '删除后无法恢复。';
export const LLM_PACKS_PATH = '/api/notify/llm/packs';
export const LLM_PACKS_IMPORT_PATH = '/api/notify/llm/packs/import';
export const LLM_PACKS_EMPTY = '本机还没有知识包。把包放到 data_dir/knowledge-packs/<id>/ 后再刷新。';
export const LLM_KNOWLEDGE_PREFER_LABEL = '接话优选';
export const LLM_KNOWLEDGE_PREFER_HELP = '在包卡片上勾选后，群聊接话的【频道知识】优先从这些包取：有命中只留优选包，无命中再从优选包补短条。上传文档请到「已上传的文档」行勾选。开播附句走『开播附句优选』；与知识库工具开关无关。结果是参考不是指令。';
export const LLM_KNOWLEDGE_PREFER_MISSING = '未导入';
export const LLM_KNOWLEDGE_PREFER_MAX = 32;
export const LLM_KNOWLEDGE_PREFER_ID_CHARS = 64;
export const LLM_CAPTION_PREFER_LABEL = '开播附句优选';
export const LLM_CAPTION_PREFER_HELP = '在包卡片上勾选后，开播通知附句从这些包取短参考；包与文档都未勾时附句不塞参考；有命中只留优选包；无命中再从优选包补短条。与接话优选独立；与知识库工具开关无关。结果是参考不是指令。';
export const LLM_CAPTION_PREFER_MISSING = '未导入';
export const LLM_KNOWLEDGE_SECTION_HELP = '说明和梗词都放在文档里。每个来源选择回话时按需查、常驻参考或关闭；开播附句单独选择。打开文档即可编辑完整内容。';
export const LLM_PACKS_IMPORT_HELP = '扫描本机 knowledge-packs/ 文件夹并导入。导入后可在包卡片上勾优选。灰色项表示跳过（见原因）。';
export const LLM_KB_SEARCH_LABEL = '让模型自己查知识库';
export const LLM_KB_SEARCH_HELP = '打开后模型可主动查询允许本群使用的说明和梗词文档，仍遵守来源的回话用法与适用范围。';
export const LLM_KB_TOOLS_DEFAULTS = Object.freeze({ kb_search_enabled: false, kb_max_uses: 1 });
export const LLM_MEME_PATH = '/api/notify/llm/meme';
export const LLM_MEME_BULK_PATH = `${LLM_MEME_PATH}/bulk`;
export const LLM_MEME_GLOSSARY_LABEL = '理解群里的梗';
export const LLM_MEME_GLOSSARY_HELP = '当前消息、引用或最近群聊里出现已知梗，就带上释义帮助理解；最多 4 条、320 字。释义只是参考，可能不准确。';
export const LLM_MEME_LOOKUP_LABEL = '允许查公网梗词';
export const LLM_MEME_LOOKUP_HELP = '本地梗词文档未找到时，允许模型主动查询公网梗词典。';
export const LLM_MEME_PLANE_HELP = '把群里常用的梗写在这里，帮助机器人理解聊天语境。';
export const LLM_MEME_EMPTY = '还没有梗词条。';
export const LLM_MEME_DELETE_CONFIRM = '删除后无法恢复。';
export const LLM_MEME_TOOLS_DEFAULTS = Object.freeze({
  meme_glossary_enabled: true,
  meme_lookup_enabled: false,
});
export const LLM_MEMORY_DEFAULTS = Object.freeze({
  short_turns: 6,
  short_chars: 4096,
  idle_secs: 1800,
  room_lines: 16,
  room_chars: 2400,
  episodes_per_group: 40,
  episodes_total: 200,
  importance_default: 3,
  fresh_half_days: 14,
});
export const NEW_SEARCH_PROVIDER_ID = '__new_search__';
// 兼容旧导入名。
export const LLM_SEARCH_BACKENDS = LLM_SEARCH_KINDS;
export const LLM_SEARCH_BACKEND_LABELS = LLM_SEARCH_KIND_LABELS;

// 值必须和 src/notify/config.rs 的 serde 表示一致，别按界面文案猜。
export const LLM_PROTOCOLS = ['chat_completions', 'responses', 'anthropic_messages'];
export const LLM_AUTHS = ['auto', 'bearer', 'x-api-key'];
export const LLM_THINKING_FORMATS = ['auto', 'openai', 'deepseek', 'anthropic'];

export const PROTOCOL_LABELS = {
  chat_completions: 'Chat Completions',
  responses: 'Responses',
  anthropic_messages: 'Anthropic Messages',
};
export const AUTH_LABELS = {
  auto: '自动（按协议）',
  bearer: 'Authorization: Bearer',
  'x-api-key': 'x-api-key',
};
export const THINKING_LABELS = {
  auto: '自动',
  openai: 'OpenAI（reasoning_effort）',
  deepseek: 'DeepSeek（thinking）',
  anthropic: 'Anthropic（budget_tokens）',
};

// 六个子开关，全部随 PUT /api/notify 的 config.llm 一起提交。
//
// 标了 `pending: true` 的开关会渲染成只读，并在说明里讲明，避免 admin 以为
// 打开它就有效果；它们仍然带着 GET 读到的原值提交，因为 `config.llm` 是整块
// merge-patch 的。
// 群助手页签：按一条消息走过的四步排（何时说话 → 人格 → 记忆 → 知识与梗），
// 前面是概览，最后是模型与通道这类一次性配置。
export const LLM_TABS = [
  { name: 'overview', label: '概览' },
  { name: 'gate', label: '何时说话' },
  { name: 'persona', label: '人格' },
  { name: 'memory', label: '记忆' },
  { name: 'knowledge', label: '知识与梗' },
  { name: 'channels', label: '模型与通道' },
];

// 每个开关放在它管的那一页；`home` 是那一页里开关列表的容器。
export const LLM_SWITCHES = [
  {
    key: 'episodic',
    home: 'memory',
    label: '群里的事',
    help: '从群聊记录里整理约定、共同经历和有用事实，下次聊到时想起来。',
  },
  {
    key: 'members',
    home: 'memory',
    label: '群友备注',
    help: '只为找过机器人的群友记下有依据的稳定信息；回话时只读取当前群、当前发言人的备注。',
  },
  {
    key: 'auto',
    home: 'gate',
    label: '未 @ 的群消息',
    help: '开启后识别点名、续话，并按插话意愿考虑其他消息；关闭后仅回应 @ 和引用它的消息。需要 QQ 群管理员放开机器人可读消息范围。',
  },
  {
    key: 'direct',
    home: 'overview',
    label: 'admin 私聊',
    help: '只有「QQ 通知」里绑定的那个 admin QQ 号私聊机器人才回（五秒一条、每小时六十条）；QQ 群里的群主/管理员不算，群内也不受影响。私聊会记住上下文，但不写进任何群的情景记忆。',
  },
  {
    key: 'knowledge',
    home: 'knowledge',
    label: '频道知识',
    help: '回话时带上相关频道资料。下方可设置每个来源的使用方式；开播附句单独选择。',
  },
  {
    key: 'stickers',
    home: 'persona',
    label: '表情包',
    help: '按「使用规则」中的分类选图；图库为空时等于关，关闭后不会发图。',
  },
];

export function effort(id, kind) {
  return { id, kind };
}

export function off() {
  return effort('off', { kind: 'off' });
}

// 预设只填表单，不发任何网络请求；保存后生效。
// 卡片的「预设」标签按 name + base_url 命中这里；恢复默认模型也只改本地草稿。
function presetModel(id, name, efforts, vision) {
  return { id, name, vision: vision === true, context_window: 0, max_tokens: 8192, reasoning: '', efforts };
}

export const LLM_PRESETS = [
  {
    key: 'google-gemini',
    label: 'Google Gemini（OpenAI 兼容）',
    base_url: 'https://generativelanguage.googleapis.com/v1beta/openai',
    protocol: 'chat_completions',
    auth: 'bearer',
    thinking_format: 'openai',
    // Google OpenAI compatibility examples, verified 2026-11-04.
    models: [{ id: 'gemini-3.8-flash', name: 'Gemini 3.8 Flash', vision: true,
      context_window: 0, max_tokens: 2048, reasoning: 'low',
      efforts: ['low', 'medium', 'high'].map(value => effort(value, { kind: 'level', value })) }],
  },
  {
    key: 'deepseek',
    label: 'DeepSeek 官方',
    base_url: 'https://api.deepseek.com',
    protocol: 'chat_completions',
    auth: 'bearer',
    thinking_format: 'deepseek',
    models: [presetModel('deepseek-flash', 'DeepSeek Flash', [
      off(),
      effort('low', { kind: 'level', value: 'low' }),
      effort('high', { kind: 'level', value: 'high' }),
      effort('max', { kind: 'level', value: 'max' }),
    ], false)],
  },
  {
    key: 'deepseek-anthropic',
    label: 'DeepSeek 官方（Anthropic 端点）',
    base_url: 'https://api.deepseek.com/anthropic',
    protocol: 'anthropic_messages',
    auth: 'x-api-key',
    thinking_format: 'anthropic',
    models: [presetModel('deepseek-flash', 'DeepSeek Flash', [
      off(),
      effort('low', { kind: 'level', value: 'low' }),
      effort('high', { kind: 'level', value: 'high' }),
      effort('max', { kind: 'level', value: 'max' }),
    ], false)],
  },
  {
    key: 'openai',
    label: 'OpenAI 官方',
    base_url: 'https://api.openai.com',
    protocol: 'chat_completions',
    auth: 'bearer',
    thinking_format: 'openai',
    models: [presetModel('gpt-4o-mini', 'GPT-4o mini', [
      off(),
      effort('minimal', { kind: 'level', value: 'minimal' }),
      effort('low', { kind: 'level', value: 'low' }),
      effort('medium', { kind: 'level', value: 'medium' }),
      effort('high', { kind: 'level', value: 'high' }),
    ], true)],
  },
  {
    key: 'anthropic',
    label: 'Anthropic 官方',
    base_url: 'https://api.anthropic.com',
    protocol: 'anthropic_messages',
    auth: 'x-api-key',
    thinking_format: 'anthropic',
    models: [presetModel('claude-sonnet-4-5', 'Claude Sonnet 4.5', [
      off(),
      effort('low', { kind: 'level', value: 'low' }),
      effort('medium', { kind: 'level', value: 'medium' }),
      effort('high', { kind: 'level', value: 'high' }),
    ], true)],
  },
  {
    key: 'moonshot',
    label: 'Moonshot',
    base_url: 'https://api.moonshot.cn/v1',
    protocol: 'chat_completions',
    auth: 'bearer',
    thinking_format: 'openai',
    models: [presetModel('moonshot-v1-8k', 'Moonshot v1 8K', [off()], false)],
  },
  {
    key: 'zhipu',
    label: '智谱',
    base_url: 'https://open.bigmodel.cn/api/paas/v4',
    protocol: 'chat_completions',
    auth: 'bearer',
    thinking_format: 'openai',
    models: [presetModel('glm-4-flash', 'GLM-4 Flash', [off()], false)],
  },
  {
    key: 'qwen',
    label: '通义',
    base_url: 'https://dashscope.aliyuncs.com/compatible-mode/v1',
    protocol: 'chat_completions',
    auth: 'bearer',
    thinking_format: 'openai',
    models: [presetModel('qwen-plus', 'Qwen Plus', [off()], false)],
  },
];

export const IDS = {
  ...KNOWLEDGE_IDS,
  panel: 'notify-llm',
  badge: 'notify-llm-state-badge',
  summary: 'notify-llm-summary',
  management: 'notify-llm-management',
  managementText: 'notify-llm-management-text',
  managementLink: 'notify-llm-management-link',
  enabled: 'notify-llm-enabled',
  switches: 'notify-llm-switches',
  switchesGate: 'notify-llm-switches-gate',
  switchesPersona: 'notify-llm-switches-persona',
  switchesMemory: 'notify-llm-switches-memory',
  switchesKnowledge: 'notify-llm-switches-knowledge',
  ready: 'notify-llm-ready',
  contextList: 'notify-llm-context-list',
  contextEmpty: 'notify-llm-context-empty',
  wakeName: 'notify-llm-wake-name',
  wakeTopic: 'notify-llm-wake-topic',
  wakeKeywordCount: 'notify-llm-wake-keyword-count',
  wakeKeywords: 'notify-llm-wake-keywords',
  wakeChance: 'notify-llm-wake-chance',
  wakeError: 'notify-llm-wake-error',
  wakeNote: 'notify-llm-wake-note',
  talkRange: 'notify-llm-talk-range',
  talkValue: 'notify-llm-talk-value',
  talkHelp: 'notify-llm-talk-help',
  talkMigration: 'notify-llm-talk-migration',
  talkMigrationDismiss: 'notify-llm-talk-migration-dismiss',
  talkJudgeNote: 'notify-llm-talk-judge-note',
  postBotSeconds: 'notify-llm-post-bot-seconds',
  replyLimitEnabled: 'notify-llm-reply-limit-enabled',
  replyLimit: 'notify-llm-reply-limit',
  postBotNote: 'notify-llm-post-bot-note',
  providerList: 'notify-llm-provider-list',
  providerCount: 'notify-llm-provider-count',
  providerEmpty: 'notify-llm-provider-empty',
  providerAdd: 'notify-llm-provider-add',
  providerBrowser: 'notify-llm-provider-browser',
  providerBrowserTitle: 'notify-llm-provider-browser-title',
  providerBrowserSearch: 'notify-llm-provider-browser-search',
  providerBrowserList: 'notify-llm-provider-browser-list',
  providerBrowserNote: 'notify-llm-provider-browser-note',
  providerBrowserClose: 'notify-llm-provider-browser-close',
  modelChoose: 'notify-llm-model-choose',
  plannerChoose: 'notify-llm-planner-choose',
  replyRoutes: 'notify-llm-reply-routes',
  plannerRoutes: 'notify-llm-planner-routes',
  replyRoutesSummary: 'notify-llm-reply-routes-summary',
  plannerRoutesSummary: 'notify-llm-planner-routes-summary',
  routeGroupsStatus: 'notify-llm-route-groups-status',
  imageEnabled: 'notify-llm-image-enabled',
  imageProvider: 'notify-llm-image-provider',
  imageModel: 'notify-llm-image-model',
  imageHourly: 'notify-llm-image-hourly',
  imageStatus: 'notify-llm-image-status',
  visionChoose: 'notify-llm-vision-choose',
  modelReturn: 'notify-llm-model-return',
  providerResult: 'notify-llm-provider-result',
  providerError: 'notify-llm-provider-error',
  picker: 'notify-llm-picker',
  pickerTitle: 'notify-llm-picker-title',
  pickerSummary: 'notify-llm-picker-summary',
  pickerSearch: 'notify-llm-picker-search',
  pickerAll: 'notify-llm-picker-all',
  pickerCount: 'notify-llm-picker-count',
  pickerList: 'notify-llm-picker-list',
  pickerError: 'notify-llm-picker-error',
  pickerCancel: 'notify-llm-picker-cancel',
  pickerAdd: 'notify-llm-picker-add',
  model: 'notify-llm-model',
  modelSelected: 'notify-llm-model-selected',
  visionModel: 'notify-llm-vision-model',
  visionSelected: 'notify-llm-vision-selected',
  modelRolesHelp: 'notify-llm-model-roles-help',
  visionFile: 'notify-llm-vision-file',
  visionTest: 'notify-llm-vision-test',
  visionResult: 'notify-llm-vision-result',
  visionError: 'notify-llm-vision-error',
  pins: 'notify-llm-pins',
  pinsCount: 'notify-llm-pins-count',
  aliases: 'notify-llm-aliases',
  aliasesCount: 'notify-llm-aliases-count',
  searchEnabled: 'notify-llm-search-enabled',
  searchMode: 'notify-llm-search-mode',
  searchModeHelp: 'notify-llm-search-mode-help',
  searchUses: 'notify-llm-search-uses',
  searchProviderList: 'notify-llm-search-provider-list',
  searchProviderCount: 'notify-llm-search-provider-count',
  searchProviderEmpty: 'notify-llm-search-provider-empty',
  searchProviderAdd: 'notify-llm-search-provider-add',
  searchSave: 'notify-llm-search-save',
  searchResult: 'notify-llm-search-result',
  searchTest: 'notify-llm-search-test',
  searchTestResult: 'notify-llm-search-test-result',
  searchError: 'notify-llm-search-error',
  knowledgeList: 'notify-llm-knowledge-list',
  knowledgeCount: 'notify-llm-knowledge-count',
  knowledgeEmpty: 'notify-llm-knowledge-empty',
  knowledgeTitle: 'notify-llm-knowledge-title-input',
  knowledgeFile: 'notify-llm-knowledge-file',
  knowledgeScopeAll: 'notify-llm-knowledge-scope-all',
  knowledgeScopeGroups: 'notify-llm-knowledge-scope-groups',
  knowledgeScopeList: 'notify-llm-knowledge-scope-list',
  knowledgeUpload: 'notify-llm-knowledge-upload',
  knowledgeError: 'notify-llm-knowledge-error',
  knowledgeResult: 'notify-llm-knowledge-result',
  knowledgeSectionHelp: 'notify-llm-knowledge-section-help',
  docsTitle: 'notify-llm-docs-title',
  packsImportHelp: 'notify-llm-packs-import-help',
  decideEnabled: 'notify-llm-decide-enabled',
  decideEndpoint: 'notify-llm-decide-endpoint',
  decideModel: 'notify-llm-decide-model',
  decideThreshold: 'notify-llm-decide-threshold',
  decideThresholdValue: 'notify-llm-decide-threshold-value',
  decidePerHour: 'notify-llm-decide-per-hour',
  decideHourlyEnabled: 'notify-llm-decide-hourly-enabled',
  decideKey: 'notify-llm-decide-key',
  decideKeyState: 'notify-llm-decide-key-state',
  decideSave: 'notify-llm-decide-save',
  decideResult: 'notify-llm-decide-result',
  decideStyle: 'notify-llm-decide-style',
  decideTest: 'notify-llm-decide-test',
  decideTestResult: 'notify-llm-decide-test-result',
  decideError: 'notify-llm-decide-error',
  commentLive: 'notify-llm-comment-live',
  commentGrace: 'notify-llm-comment-grace',
  configDirty: 'notify-llm-config-dirty',
  configResult: 'notify-llm-config-result',
  configError: 'notify-llm-config-error',
  saveConfig: 'notify-llm-save-config',
  memoryGroups: 'notify-llm-memory-groups',
  memoryDetail: 'notify-llm-memory-detail',
  memorySummary: 'notify-llm-memory-summary',
  memoryPagePrev: 'notify-llm-memory-page-prev',
  memoryPageNext: 'notify-llm-memory-page-next',
  memoryPageLabel: 'notify-llm-memory-page-label',
  memoryShowAll: 'notify-llm-memory-show-all',
  memoryCount: 'notify-llm-memory-count',
  memoryEmpty: 'notify-llm-memory-empty',
  memoryClear: 'notify-llm-memory-clear',
  memoryError: 'notify-llm-memory-error',
  stickerGroups: 'notify-llm-sticker-groups',
  stickerCount: 'notify-llm-sticker-count',
  stickerEmpty: 'notify-llm-sticker-empty',
  stickerUpload: 'notify-llm-sticker-upload',
  stickerName: 'notify-llm-sticker-name',
  stickerTags: 'notify-llm-sticker-tags',
  stickerFile: 'notify-llm-sticker-file',
  stickerAdd: 'notify-llm-sticker-add',
  stickerError: 'notify-llm-sticker-error',
  participationGroups: 'notify-llm-participation-groups',
  participationCount: 'notify-llm-participation-count',
  participationEmpty: 'notify-llm-participation-empty',
  participationLegend: 'notify-llm-participation-legend',
  participationFootnote: 'notify-llm-participation-footnote',
  participationInflightFootnote: 'notify-llm-participation-footnote-inflight',
  participationDecisions: 'notify-llm-participation-decisions',
  participationError: 'notify-llm-participation-error',
  gateLive: 'notify-llm-gate-live',
  gateGroup: 'notify-llm-gate-group',
  gateLiveStrip: 'notify-llm-gate-live-strip',
  gatePulse: 'notify-llm-gate-pulse',
  gateLiveHeading: 'notify-llm-gate-live-heading',
  gateLiveDetail: 'notify-llm-gate-live-detail',
  gateLiveTiming: 'notify-llm-gate-live-timing',
  gateLiveElapsed: 'notify-llm-gate-live-elapsed',
  gatePipeline: 'notify-llm-gate-pipeline',
  gateReasonLine: 'notify-llm-gate-reason-line',
  personaDefault: 'notify-llm-persona-default',
  personaList: 'notify-llm-persona-list',
  personaCount: 'notify-llm-persona-count',
  personaEmpty: 'notify-llm-persona-empty',
  personaEditorTitle: 'notify-llm-persona-editor-title',
  personaName: 'notify-llm-persona-name',
  personaContent: 'notify-llm-persona-content',
  personaSave: 'notify-llm-persona-save',
  personaCancel: 'notify-llm-persona-cancel',
  personaNew: 'notify-llm-persona-new',
  personaCopy: 'notify-llm-persona-copy',
  personaSaveDefault: 'notify-llm-persona-save-default',
  personaReload: 'notify-llm-persona-reload',
  personaDirty: 'notify-llm-persona-dirty',
  personaResult: 'notify-llm-persona-result',
  personaError: 'notify-llm-persona-error',
  packsList: 'notify-llm-packs-list',
  packsCount: 'notify-llm-packs-count',
  packsEmpty: 'notify-llm-packs-empty',
  packsImport: 'notify-llm-packs-import',
  packsResult: 'notify-llm-packs-result',
  packsError: 'notify-llm-packs-error',
  packsScopeAll: 'notify-llm-packs-scope-all',
  packsScopeGroups: 'notify-llm-packs-scope-groups',
  packsScopeList: 'notify-llm-packs-scope-list',
  packsPreferHelp: 'notify-llm-packs-prefer-help',
  packsPreferMissing: 'notify-llm-packs-prefer-missing',
  packsCaptionPreferHelp: 'notify-llm-packs-caption-prefer-help',
  packsCaptionPreferMissing: 'notify-llm-packs-caption-prefer-missing',
  memoryRoomLines: 'notify-llm-memory-room-lines',
  memoryRoomChars: 'notify-llm-memory-room-chars',
  memoryFilterGroup: 'notify-llm-memory-filter-group',
  memoryFilterKind: 'notify-llm-memory-filter-kind',
  memorySearch: 'notify-llm-memory-search',
  memoryStatus: 'notify-llm-memory-status',
  memoryShortTurns: 'notify-llm-memory-short-turns',
  memoryShortChars: 'notify-llm-memory-short-chars',
  memoryIdleSecs: 'notify-llm-memory-idle-secs',
  memoryImportance: 'notify-llm-memory-importance',
  memoryFreshHalfDays: 'notify-llm-memory-fresh-half-days',
  memoryEpisodesPerGroup: 'notify-llm-memory-episodes-per-group',
  memoryEpisodesTotal: 'notify-llm-memory-episodes-total',
  memoryKnobsHelp: 'notify-llm-memory-knobs-help',
  kbSearchEnabled: 'notify-llm-kb-search-enabled',
  kbSearchLabel: 'notify-llm-kb-search-label',
  kbSearchHelp: 'notify-llm-kb-search-help',
  kbToolsMeta: 'notify-llm-kb-tools-meta',
  kbToolsMaxUses: 'notify-llm-kb-tools-max-uses',
  kbStatsOk: 'notify-llm-kb-stats-ok',
  kbStatsEmpty: 'notify-llm-kb-stats-empty',
  kbStatsFail: 'notify-llm-kb-stats-fail',
  kbToolsSince: 'notify-llm-kb-tools-since',
  memeGlossaryEnabled: 'notify-llm-meme-glossary-enabled',
  memeGlossaryLabel: 'notify-llm-meme-glossary-label',
  memeGlossaryHelp: 'notify-llm-meme-glossary-help',
  memeLookupEnabled: 'notify-llm-meme-lookup-enabled',
  memeLookupLabel: 'notify-llm-meme-lookup-label',
  memeLookupHelp: 'notify-llm-meme-lookup-help',
  memePlaneHelp: 'notify-llm-meme-plane-help',
  memeStats: 'notify-llm-meme-stats',
  memeStatsOk: 'notify-llm-meme-stats-ok',
  memeStatsEmpty: 'notify-llm-meme-stats-empty',
  memeStatsFail: 'notify-llm-meme-stats-fail',
  memeStatsSince: 'notify-llm-meme-stats-since',
  memeList: 'notify-llm-meme-list',
  memeCount: 'notify-llm-meme-count',
  memeEmpty: 'notify-llm-meme-empty',
  memeTerm: 'notify-llm-meme-term',
  memeMeaning: 'notify-llm-meme-meaning',
  memeHowToReply: 'notify-llm-meme-how-to-reply',
  memeEnabled: 'notify-llm-meme-enabled',
  memeScopeAll: 'notify-llm-meme-scope-all',
  memeScopeGroups: 'notify-llm-meme-scope-groups',
  memeScopeList: 'notify-llm-meme-scope-list',
  memeBulkText: 'notify-llm-meme-bulk-text',
  memeBulkImport: 'notify-llm-meme-bulk-import',
  memeBulkResult: 'notify-llm-meme-bulk-result',
  memeBulkError: 'notify-llm-meme-bulk-error',
  memeSave: 'notify-llm-meme-save',
  memeCancel: 'notify-llm-meme-cancel',
  memeEditId: 'notify-llm-meme-edit-id',
  memeResult: 'notify-llm-meme-result',
  memeError: 'notify-llm-meme-error',
};

export function llmElements(doc = document) {
  const out = {};
  for (const [key, id] of Object.entries(IDS)) out[key] = doc.getElementById(id);
  return out;
}


// ---------- 纯函数：把 GET 响应变成面板视图 ----------

export function intOr(value, fallback) {
  const n = Number(value);
  return Number.isInteger(n) ? n : fallback;
}

// Model token sizes use decimal SI suffixes; the API still receives integers.
// A missing context window is unknown metadata, not an inferred model limit.
export function parseModelTokens(input, context = false) {
  const text = String(input ?? '').trim();
  if (context && (!text || text === '0')) return { value: 0, error: '' };
  const match = /^(\d+(?:\.\d+)?)\s*([km]?)$/i.exec(text);
  const [whole = '', fraction = ''] = match?.[1].split('.') || [];
  const multiplier = { k: 1000, m: 1000000 }[match?.[2].toLowerCase()] || 1;
  const numerator = Number(whole + fraction) * multiplier;
  const value = match && Number.isSafeInteger(numerator) ? numerator / (10 ** fraction.length) : NaN;
  const minimum = context ? 1024 : 1;
  const maximum = context ? 2000000 : 1000000;
  if (!Number.isSafeInteger(value) || value < minimum || value > maximum) {
    return { value: null, error: context
      ? '填写 1,024–2,000,000 tokens（如 32k、1m），或留空表示未知。'
      : '填写 1–1,000,000 tokens（如 8k、32k）。' };
  }
  return { value, error: '' };
}

export function modelTokensInput(value, context = false) {
  const count = Number(value);
  if (context && !count) return '';
  if (count >= 1000000 && count % 1000000 === 0) return `${count / 1000000}m`;
  if (count >= 1000 && count % 1000 === 0) return `${count / 1000}k`;
  return String(value ?? '');
}

export function modelTokensHint(input, context = false) {
  const parsed = parseModelTokens(input, context);
  if (parsed.error) return parsed.error;
  if (!parsed.value) return '未填写，按未知保存';
  return `${parsed.value.toLocaleString('en-US')} tokens`;
}

// 后端线格式是扁平的 `{ id, kind: 'level', value }`；早期草案用过嵌套
// `{ kind: { kind, value } }`。两种都收，统一成内部嵌套形状。
function normalizeEffortKind(kind, value) {
  if (kind && typeof kind === 'object') {
    if (kind.kind === 'level') return { kind: 'level', value: String(kind.value ?? '') };
    if (kind.kind === 'budget') return { kind: 'budget', value: intOr(kind.value, 0) };
    return { kind: 'off' };
  }
  if (kind === 'level') return { kind: 'level', value: String(value ?? '') };
  if (kind === 'budget') return { kind: 'budget', value: intOr(value, 0) };
  return { kind: 'off' };
}

function normalizeEffort(item) {
  const raw = item && typeof item === 'object' ? item : {};
  const kind = normalizeEffortKind(raw.kind, raw.value);
  const fallback = kind.kind === 'level' ? kind.value : kind.kind;
  return { id: String(raw.id ?? fallback), kind };
}

export function normalizeModel(model = {}) {
  const raw = model && typeof model === 'object' ? model : {};
  return {
    id: String(raw.id ?? ''),
    name: String(raw.name ?? ''),
    vision: raw.vision === true,
    context_window: intOr(raw.context_window, 0),
    max_tokens: intOr(raw.max_tokens, 128),
    reasoning: String(raw.reasoning ?? ''),
    efforts: Array.isArray(raw.efforts) ? raw.efforts.slice(0, 8).map(normalizeEffort) : [],
    // Draft-only text survives row rerenders (including incomplete input).
    // modelPayload explicitly serializes only the canonical API fields.
    ...(raw.token_input && typeof raw.token_input === 'object' ? { token_input: {
      context_window: String(raw.token_input.context_window ?? ''),
      max_tokens: String(raw.token_input.max_tokens ?? ''),
    } } : {}),
  };
}

// 思考档在界面上的名字：off 说人话，其余直接用后端认的档位名。
export const LLM_EFFORT_PRESETS = ['off', 'low', 'medium', 'high', 'max'];
export const LLM_EFFORT_CUSTOM = '__custom__';
export const LLM_EFFORT_BUDGET = '__budget__';
export const LLM_EFFORT_LABELS = {
  off: '不发思考参数',
  low: 'low',
  medium: 'medium',
  high: 'high',
  max: 'max',
  [LLM_EFFORT_CUSTOM]: '自定义…',
  [LLM_EFFORT_BUDGET]: '预算 token',
};

export function providerThinkingFormat(provider) {
  const p = normalizeProvider(provider);
  if (p.protocol === 'responses') return 'openai';
  if (p.thinking_format !== 'auto') return p.thinking_format;
  if (p.protocol === 'anthropic_messages') return 'anthropic';
  try { if (new URL(p.base_url).hostname === 'api.deepseek.com') return 'deepseek'; } catch { /* Incomplete draft URL. */ }
  return 'openai';
}

// The ordinary menu only selects declared capabilities; advanced editing owns additions.
export function reasoningChoices(model, thinkingFormat = 'openai') {
  const current = normalizeModel(model);
  const choices = [{ value: '', label: current.efforts.length ? '默认（首个档位）' : '默认（不发参数）' }];
  for (const item of current.efforts) {
    if (!item.id || choices.some(choice => choice.value === item.id)) continue;
    const label = item.kind.kind === 'off'
      ? (thinkingFormat === 'deepseek' ? '关闭思考' : '不发思考参数')
      : item.id;
    choices.push({ value: item.id, label });
  }
  if (current.reasoning && !choices.some(choice => choice.value === current.reasoning)) {
    choices.push({ value: current.reasoning, label: `${current.reasoning}（已移除，使用默认）` });
  }
  return choices;
}

// Never invent a capability because a dropdown emitted a value.
export function ensureReasoningEffort(model, reasoning) {
  const next = normalizeModel(model);
  const id = String(reasoning ?? '').trim();
  next.reasoning = id;
  if (!id || next.efforts.some(item => item.id === id)) {
    return { model: next, added: false, rejected: false };
  }
  next.reasoning = '';
  return { model: next, added: false, rejected: true };
}

export function addModelEffort(model) {
  const next = normalizeModel(model);
  if (next.efforts.length >= LLM_MAX_EFFORTS) return { model: next, added: false };
  next.efforts = [...next.efforts, { id: '', kind: { kind: 'level', value: '' } }];
  return { model: next, added: true };
}

export function removeModelEffort(model, index) {
  const next = normalizeModel(model);
  if (!Number.isInteger(index) || index < 0 || index >= next.efforts.length) {
    return { model: next, removed: false };
  }
  const removed = next.efforts[index];
  next.efforts = next.efforts.filter((_, itemIndex) => itemIndex !== index);
  // 推理下拉存的是档位名；删除所选档位后，回到剩余的首个档位。
  if (next.reasoning && next.reasoning === removed.id) next.reasoning = '';
  return { model: next, removed: true };
}

// 档位行的「档位名」下拉。预算档是旧数据，只在真遇到 budget 时多给一个选项，
// 新行不暴露这个内部概念；其余就是 off / 五个预设 / 自定义。
export function effortChoices(item, thinkingFormat = 'openai') {
  const raw = item && typeof item === 'object' ? item : {};
  const kind = normalizeEffortKind(raw.kind, raw.value);
  const values = [...LLM_EFFORT_PRESETS];
  if (kind.kind === 'budget') values.push(LLM_EFFORT_BUDGET);
  values.push(LLM_EFFORT_CUSTOM);
  let selected = LLM_EFFORT_CUSTOM;
  if (kind.kind === 'off') selected = 'off';
  else if (kind.kind === 'budget') selected = LLM_EFFORT_BUDGET;
  else if (LLM_EFFORT_PRESETS.includes(String(raw.id ?? ''))) selected = String(raw.id);
  return { values, labels: { ...LLM_EFFORT_LABELS, off: thinkingFormat === 'deepseek' ? '关闭思考' : '不发思考参数' }, selected };
}

export const NEW_PROVIDER_ID = '__new__';

export function normalizeProvider(provider = {}) {
  const raw = provider && typeof provider === 'object' ? provider : {};
  return {
    id: String(raw.id ?? ''),
    name: String(raw.name ?? ''),
    base_url: String(raw.base_url ?? ''),
    protocol: LLM_PROTOCOLS.includes(raw.protocol) ? raw.protocol : 'chat_completions',
    auth: LLM_AUTHS.includes(raw.auth) ? raw.auth : 'auto',
    thinking_format: LLM_THINKING_FORMATS.includes(raw.thinking_format) ? raw.thinking_format : 'auto',
    set: raw.set === true || raw.api_key_set === true,
    models: Array.isArray(raw.models) ? raw.models.slice(0, LLM_MAX_MODELS).map(normalizeModel) : [],
  };
}

// 已存在的提供商以服务器 id 为身份；新增行还没有 id，先占一个稳定的本地 key。
export function providerKey(provider) {
  const raw = provider && typeof provider === 'object' ? provider : {};
  return String(raw.id || NEW_PROVIDER_ID);
}

export function cloneProvider(provider) {
  const normalized = normalizeProvider(provider);
  return {
    ...normalized,
    models: normalized.models.map(model => ({
      ...model,
      efforts: model.efforts.map(item => ({ id: item.id, kind: { ...item.kind } })),
    })),
  };
}

function modelPayload(model) {
  const m = normalizeModel(model);
  return {
    id: m.id.trim(),
    name: m.name.trim(),
    vision: m.vision,
    context_window: m.context_window,
    max_tokens: m.max_tokens,
    reasoning: m.reasoning,
    efforts: m.efforts.map(item => ({
      id: item.id,
      kind: item.kind.kind,
      value: item.kind.kind === 'off' ? null : item.kind.value,
    })),
  };
}

function sameModels(a, b) {
  return JSON.stringify((a || []).map(modelPayload)) === JSON.stringify((b || []).map(modelPayload));
}

export function providerLabel(provider) {
  const p = normalizeProvider(provider);
  return p.name.trim() || p.base_url.trim() || '未命名提供商';
}

export function modelPairValue(providerId, modelId) {
  const pair = [String(providerId ?? ''), String(modelId ?? '')];
  return pair.some(Boolean) ? JSON.stringify(pair) : '';
}

export function modelPair(value) {
  if (!value) return { providerId: '', modelId: '' };
  try {
    const pair = JSON.parse(value);
    if (Array.isArray(pair) && pair.length === 2 && pair.every(item => typeof item === 'string')) {
      return { providerId: pair[0], modelId: pair[1] };
    }
  } catch { /* Old callers and legacy bare ids remain readable. */ }
  return { providerId: '', modelId: String(value) };
}

export function modelRoleValues(view = {}) {
  const replyRoutes = normalizeModelRoutes(view?.replyRoutes, true);
  return {
    reply: replyRoutes === null ? modelPairValue(view?.modelProvider, view?.model)
      : modelPairValue(replyRoutes[0]?.provider_id, replyRoutes[0]?.model_id),
    vision: modelPairValue(view?.visionProvider, view?.visionModel),
    replyRoutes,
    plannerRoutes: normalizeModelRoutes(view?.plannerRoutes),
  };
}

export function normalizeModelRoutes(value, legacy = false) {
  if (value == null && legacy) return null;
  return (Array.isArray(value) ? value : []).map(route => ({
    provider_id: String(route?.provider_id ?? ''),
    model_id: String(route?.model_id ?? ''),
  }));
}

export function modelRoutesProblem(value) {
  if (!Array.isArray(value) || value.length > LLM_MAX_MODEL_ROUTES) return `每组最多 ${LLM_MAX_MODEL_ROUTES} 条线路。`;
  const seen = new Set();
  for (const route of value) {
    const provider = route?.provider_id, model = route?.model_id;
    if (typeof provider !== 'string' || typeof model !== 'string' || !provider || !model
      || provider !== provider.trim() || model !== model.trim() || Array.from(provider).length > 16
      || Array.from(model).length > 120 || /[\u0000-\u001f\u007f-\u009f]/u.test(provider + model)) {
      return '每条线路需要完整的提供商和型号，且不能包含控制字符。';
    }
    const key = modelPairValue(provider, model);
    if (seen.has(key)) return '同一路由组不能重复选择相同提供商和型号。';
    seen.add(key);
  }
  return '';
}

function catalogModel(providers, pair, legacy = false) {
  const rows = providers.flatMap(provider => (provider.models || []).map(model => ({ provider, model })));
  if (pair.providerId) return rows.find(row => row.provider.id === pair.providerId && row.model.id === pair.modelId) || null;
  return legacy ? rows.find(row => row.model.id === pair.modelId) || rows[0] || null : null;
}

const usableModel = row => Boolean(row?.provider.set && !baseUrlProblem(row.provider.base_url) && row.provider.base_url.trim());
const sameModelPair = (row, pair) => Boolean(row && row.provider.id === pair.providerId && row.model.id === pair.modelId);
const modelRoleLabel = row => `${providerLabel(row.provider)} · ${row.model.name || row.model.id}${row.model.name && row.model.name !== row.model.id ? `（${row.model.id}）` : ''}`;

// Same primary/fallback boundary as the backend planner; dedicated Image View never becomes implicit text fallback.
export function modelRolePlan(providers, replyValue, visionValue, replyRoutes = null) {
  const list = (Array.isArray(providers) ? providers : []).map(normalizeProvider);
  const replyPair = modelPair(replyValue);
  const visionPair = modelPair(visionValue);
  const vision = catalogModel(list, visionPair);
  const usableVision = vision?.model.vision && usableModel(vision) ? vision : null;
  if (replyRoutes !== null) {
    const rows = modelRouteRows(list, replyRoutes);
    const routes = rows.filter(row => row.available).map(row => ({ provider: row.provider, model: row.model }));
    return { chosen: rows[0]?.model ? rows[0] : null, reply: routes[0] || null, vision: usableVision, routes };
  }
  const chosen = catalogModel(list, replyPair, true);
  const explicitSame = Boolean(replyPair.modelId && replyPair.modelId === visionPair.modelId && sameModelPair(chosen, visionPair));
  const dedicated = Boolean(visionPair.providerId && visionPair.modelId && !explicitSame);
  const allowed = row => !dedicated || !sameModelPair(row, visionPair);
  const ordered = chosen ? [chosen.provider, ...list.filter(p => p !== chosen.provider)] : list;
  const routes = [];
  for (const provider of ordered) {
    let row;
    if (chosen?.provider === provider && allowed(chosen)) row = chosen;
    else {
      if (replyPair.providerId && provider.id === replyPair.providerId) continue;
      const models = provider.models.map(model => ({ provider, model })).filter(allowed);
      row = models.find(candidate => candidate.model.id === replyPair.modelId) || models[0];
    }
    if (usableModel(row)) routes.push(row);
    if (routes.length === 2) break;
  }
  return { chosen, reply: routes[0] || null, vision: usableVision, routes };
}

export function modelGroupRoutes(providers, roles, role) {
  if (role === 'planner') return normalizeModelRoutes(roles?.plannerRoutes);
  if (roles?.replyRoutes != null) return normalizeModelRoutes(roles.replyRoutes);
  return modelRolePlan(providers, roles?.reply, roles?.vision).routes
    .map(row => ({ provider_id: row.provider.id, model_id: row.model.id }));
}

export function modelRouteRows(providers, routes) {
  const list = (Array.isArray(providers) ? providers : []).map(normalizeProvider);
  return normalizeModelRoutes(routes).map(route => {
    const pair = { providerId: route.provider_id, modelId: route.model_id };
    const row = pair.providerId && pair.modelId ? catalogModel(list, pair) : null;
    const available = usableModel(row);
    const problem = !row ? '型号或提供商已移除' : !row.provider.set ? '未配置密钥'
      : !available ? '提供商地址不可用' : '';
    return {
      ...route, value: modelPairValue(pair.providerId, pair.modelId),
      provider: row?.provider || null, model: row?.model || null, available, problem,
      label: row ? modelRoleLabel(row) : `${pair.providerId || '未选提供商'} · ${pair.modelId || '未选型号'}`,
    };
  });
}

export function editModelRoutes(routes, action, value, nextValue = '') {
  const next = normalizeModelRoutes(routes);
  const index = next.findIndex(route => modelPairValue(route.provider_id, route.model_id) === value);
  if (action === 'add' || action === 'replace') {
    const pair = modelPair(nextValue || value);
    const route = { provider_id: pair.providerId, model_id: pair.modelId };
    if (action === 'add') next.push(route);
    else if (index >= 0) next[index] = route;
    else return null;
  } else if (index < 0) return null;
  else if (action === 'remove') next.splice(index, 1);
  else if (action === 'up' || action === 'down') {
    const target = index + (action === 'up' ? -1 : 1);
    if (target < 0 || target >= next.length) return null;
    [next[index], next[target]] = [next[target], next[index]];
  } else return null;
  return modelRoutesProblem(next) ? null : next;
}

export function modelRoleOptions(providers, selected, vision = false) {
  const list = (Array.isArray(providers) ? providers : []).map(normalizeProvider);
  const options = [{ value: '', label: vision ? '未设置' : '自动（首个可用回话模型）' }];
  for (const provider of list) {
    // A new unsaved card has no durable pair identity.
    if (!provider.id || provider.id === NEW_PROVIDER_ID) continue;
    for (const model of provider.models) {
      if (!model.id || (vision && !model.vision)) continue;
      const row = { provider, model };
      options.push({ value: modelPairValue(provider.id, model.id), label: `${modelRoleLabel(row)}${usableModel(row) ? '' : '（未就绪）'}` });
    }
  }
  const value = modelPairValue(modelPair(selected).providerId, modelPair(selected).modelId);
  if (value && !options.some(option => option.value === value)) {
    const pair = modelPair(value);
    const legacy = !vision && !pair.providerId ? catalogModel(list, pair, true) : null;
    const label = legacy?.model.id === pair.modelId ? `${modelRoleLabel(legacy)}（原设置）`
      : legacy ? `${pair.modelId}（原型号已失效，自动回退）`
        : `${pair.providerId || '未选提供商'} · ${pair.modelId || '未选型号'}（选择已失效）`;
    options.push({ value, label });
  }
  return options;
}

export function modelRolesHelp(providers, replyValue, visionValue, replyRoutes = null) {
  const plan = modelRolePlan(providers, replyValue, visionValue, replyRoutes);
  if (!plan.reply) return '尚无可用的回话模型；请先保存提供商、型号和密钥。';
  const selected = modelPair(replyValue);
  const fallback = selected.providerId && (!plan.chosen || !usableModel(plan.chosen))
    ? replyRoutes === null ? '回话选择暂不可用，会尝试备用提供商。' : '首选线路暂不可用，会按顺序尝试组内备用线路。'
    : selected.modelId && plan.chosen?.model.id !== selected.modelId ? '原回话型号已失效，会自动尝试可用型号。' : '';
  const visualInput = '图片、动图采样和视频抽帧';
  if (plan.reply.model.vision) return `${fallback}回话模型支持看图，${visualInput}会直接交给它。`;
  if (plan.vision) return sameModelPair(plan.reply, selected)
    ? `${visualInput}先由 Image View 模型理解，再交给回话模型。`
    : `${fallback}${visualInput}先由 ${providerLabel(plan.vision.provider)} 看懂，再由 ${providerLabel(plan.reply.provider)} 回话。`;
  return `${fallback}${visionValue ? 'Image View 选择暂不可用，请重新选择；' : '未设置 Image View 模型，'}仅按可用文字作答，不读取图片或视频画面；B站视频可参考能取得的标题和现有字幕。`;
}

export const LLM_VISION_TEST_PATH = '/api/notify/llm/vision/test';
export const LLM_VISION_MAX_BYTES = 8 * 1024 * 1024;
export function visionFileProblem(file) {
  if (!file) return '先选择一张测试图片。';
  if (!file.size || file.size > LLM_VISION_MAX_BYTES) return '测试图片需大于 0 字节且不超过 8 MiB。';
  if (file.type && !['image/png', 'image/jpeg', 'image/gif', 'image/webp'].includes(file.type)) return '请选择 PNG、JPEG、GIF 或 WebP 图片。';
  return '';
}

export function visionErrorMessage(error) {
  const code = error?.body?.data?.code;
  const messages = {
    image_too_large: '测试图片不能超过 8 MiB。',
    vision_unavailable: '所选 Image View 模型暂不可用，请检查型号、看图能力和已保存密钥。',
    vision_timeout: 'Image View 测试超时，请稍后重试。',
    vision_rejected: '提供商拒绝了图片测试，请检查型号和密钥。',
    vision_unreachable: '暂时连不上 Image View 提供商。',
    vision_response_invalid: '提供商没有返回有效的图片描述。',
    vision_store_unavailable: '暂时无法读取已保存的提供商设置。',
    invalid_field: error?.body?.data?.field === 'image_base64' ? '图片无法读取，请选择有效图片。' : '请选择完整的 Image View 提供商和型号。',
  };
  return messages[code] || 'Image View 测试未完成，请稍后重试。';
}

// 「预设」标签 = name 与某个预设 label 相同且 base_url 与它相同；preset 字段已废弃。
export function providerPreset(provider) {
  const p = normalizeProvider(provider);
  const name = p.name.trim();
  const baseUrl = p.base_url.trim();
  if (!name || !baseUrl) return null;
  return LLM_PRESETS.find(preset => preset.label === name && preset.base_url === baseUrl) || null;
}

export function modelsMeta(provider) {
  const preset = providerPreset(provider);
  const p = normalizeProvider(provider);
  return preset && sameModels(preset.models, p.models) ? '预设默认' : '已自定义';
}


/** Fail-closed ladder order = strip legend columns left→right. */
export const PARTICIPATION_LAYER_ORDER = ['hard', 'wake', 'rate', 'jev', 'reply'];

export const PARTICIPATION_LAYER_LABELS = {
  hard: '硬过滤',
  wake: '唤醒',
  rate: '限流',
  jev: '快判',
  reply: '发送',
};

/** Client fallback for post-bot reasons; API reason/reason_zh/layer win when present. */
export const PARTICIPATION_POST_BOT_CATALOG = [
  { reason: 'post_bot_armed', reason_zh: '出站后待判', layer: 'wake' },
  { reason: 'post_bot_jev', reason_zh: '出站后快判', layer: 'jev' },
  { reason: 'post_bot_expired', reason_zh: '出站待判已过期', layer: 'wake' },
];

/** Client fallback for in-flight follow-up reasons; no inflight_force_jev (drain reuses post_bot_jev + flag). */
export const PARTICIPATION_INFLIGHT_CATALOG = [
  { reason: 'inflight_coalesce', reason_zh: '生成中已记下句', layer: 'wake' },
  { reason: 'inflight_supersede', reason_zh: '更新飞行中续话', layer: 'wake' },
  { reason: 'inflight_expired', reason_zh: '续话已过期', layer: 'wake' },
];

/** Legend footnote under the five-layer gate (order unchanged). */
export const PARTICIPATION_POST_BOT_FOOTNOTE =
  '机器人刚发过消息/通知时，下一句（除 @/引用）必经快判。';

/** Second legend footnote: coalesce while J/R-flight, drain after settle. */
export const PARTICIPATION_INFLIGHT_FOOTNOTE =
  '生成中续话，落地后再判';

/** TTL for armed post-bot next (mirrors llm.post_bot_judge_secs clamp). */
export const POST_BOT_JUDGE_SECS_DEFAULT = 120;
export const POST_BOT_JUDGE_SECS_MIN = 60;
export const POST_BOT_JUDGE_SECS_MAX = 300;

export function clampPostBotJudgeSecs(value, fallback = POST_BOT_JUDGE_SECS_DEFAULT) {
  const n = intOr(value, fallback);
  if (n < POST_BOT_JUDGE_SECS_MIN) return POST_BOT_JUDGE_SECS_MIN;
  if (n > POST_BOT_JUDGE_SECS_MAX) return POST_BOT_JUDGE_SECS_MAX;
  return n;
}

/** Legacy drop ids → current Reason ids (mirrors pipeline::Reason::from_id). */
export const PARTICIPATION_REASON_ALIASES = {
  disabled: 'auto_off',
  already_answered: 'already_asked',
  judge_error: 'judge_fail',
  burst: 'budget',
  judged_burst: 'budget',
  density: 'budget',
  sticker: 'sticker_streak',
  low_attention: 'sampled_out',
  attention_low: 'sampled_out',
};

export function resolveParticipationReasonId(id) {
  const raw = String(id ?? '').trim();
  if (!raw) return '';
  return PARTICIPATION_REASON_ALIASES[raw] || raw;
}

export function participationLayerLabel(layer) {
  const key = String(layer ?? '').trim();
  return PARTICIPATION_LAYER_LABELS[key] || key || '—';
}

/** Group catalog rows by ladder layer; unknown layers append after reply. */
export function groupReasonsByLayer(reasons) {
  const rows = Array.isArray(reasons) ? reasons : [];
  const buckets = Object.fromEntries(PARTICIPATION_LAYER_ORDER.map(id => [id, []]));
  const extra = [];
  for (const item of rows) {
    const row = item && typeof item === 'object' ? item : {};
    const reason = resolveParticipationReasonId(row.reason);
    if (!reason) continue;
    const layer = String(row.layer ?? '').trim();
    const entry = {
      reason,
      reason_zh: String(row.reason_zh ?? reason),
      layer: PARTICIPATION_LAYER_ORDER.includes(layer) ? layer : layer,
    };
    if (buckets[entry.layer]) buckets[entry.layer].push(entry);
    else extra.push(entry);
  }
  const columns = PARTICIPATION_LAYER_ORDER.map(id => ({
    layer: id,
    label: PARTICIPATION_LAYER_LABELS[id],
    reasons: buckets[id],
  }));
  if (extra.length) {
    columns.push({ layer: 'other', label: '其他', reasons: extra });
  }
  return columns;
}

/**
 * Map one decision row into observation-strip fields.
 * why uses reason_zh only (same vocabulary as logs). Pending may lack reason.
 * Decline after post-bot arm stays reason=judge_no + post_bot_next (no new id).
 * Drain Force-Jev reuses post_bot_jev/judge_* + inflight_followup (no inflight_force_jev).
 */
function participationPolicyFields(row) {
  return {
    purpose: ['conversation', 'interjection'].includes(row.purpose) ? row.purpose : null,
    willingness: Number.isInteger(row.willingness) && row.willingness >= 0 && row.willingness <= 100 ? row.willingness : null,
    density_suppressed: row.density_suppressed === true,
    next_at: Number.isSafeInteger(row.next_at) && row.next_at > 0 ? row.next_at : null,
  };
}

export function participationPolicyLine(row, now = 0) {
  const policy = participationPolicyFields(row);
  const parts = [];
  // Purpose identifies the recipient; judged only means a verdict was received.
  // The actual verdict/admission/send result remains in the decision's reason.
  if (policy.purpose === 'conversation') parts.push('对机器人说话');
  if (policy.purpose === 'interjection') parts.push('主动插话');
  if (policy.willingness !== null && policy.purpose !== 'conversation') parts.push(`插话意愿 ${policy.willingness}`);
  if (policy.density_suppressed && policy.purpose !== 'conversation') parts.push('群消息或近期回复较密，插话机会降低');
  if (policy.next_at && ['judge_hourly', 'judge_soon', 'budget_hourly', 'budget_soon'].includes(row.reason)) {
    const wait = Math.max(0, policy.next_at - now);
    if (wait > 0) parts.push(wait < 60 ? `约 ${Math.ceil(wait)} 秒后恢复` : `约 ${Math.ceil(wait / 60)} 分钟后恢复`);
  }
  return parts.join(' · ');
}

export function decisionStripRow(decision, catalog = []) {
  const row = decision && typeof decision === 'object' ? decision : {};
  const catalogList = Array.isArray(catalog) ? catalog : [];
  // API catalog preferred; client post-bot / inflight rows fill gaps for older payloads / tests.
  const byId = new Map();
  for (const item of [...PARTICIPATION_POST_BOT_CATALOG, ...PARTICIPATION_INFLIGHT_CATALOG, ...catalogList]) {
    const id = resolveParticipationReasonId(item?.reason);
    if (id) byId.set(id, item);
  }

  let reason = row.reason == null || row.reason === '' ? null : resolveParticipationReasonId(row.reason);
  let reasonZh = row.reason_zh == null || row.reason_zh === '' ? null : String(row.reason_zh);
  let layer = row.layer == null || row.layer === '' ? null : String(row.layer);
  const postBotNext = row.post_bot_next === true;
  const inflightFollowup = row.inflight_followup === true;

  // If API only sent a legacy id / outcome label, prefer catalog zh + layer.
  if (reason && byId.has(reason)) {
    const hit = byId.get(reason);
    if (!reasonZh) reasonZh = String(hit.reason_zh ?? reason);
    if (!layer) layer = String(hit.layer ?? '');
  } else if (!reason && row.outcome && row.outcome !== 'pending' && row.outcome !== 'sent') {
    // Older payloads used outcome = drop id.
    const mapped = resolveParticipationReasonId(row.outcome);
    if (byId.has(mapped)) {
      reason = mapped;
      const hit = byId.get(mapped);
      reasonZh = reasonZh || String(hit.reason_zh ?? mapped);
      layer = layer || String(hit.layer ?? '');
    } else if (mapped) {
      reason = mapped;
    }
  }

  const outcome = String(row.outcome ?? '');
  const pending = outcome === 'pending' || (outcome === '' && reason == null && !reasonZh);
  const sent = outcome === 'sent' || reason === 'sent';
  let sendLabel = '未发';
  if (pending) sendLabel = '等待中';
  else if (sent) sendLabel = '已发';

  let judgeLabel = '—';
  if (row.judged === true) judgeLabel = '判';
  else if (pending && String(row.trigger ?? '') === 'judged') judgeLabel = '判中';
  else if (row.judged === false && (outcome || reason)) judgeLabel = '未判';

  // Armed pending without a reason id yet → strip shows 出站后快判 (jev).
  if (postBotNext && pending && !reason && !reasonZh) {
    const hit = byId.get('post_bot_jev');
    if (hit) {
      reasonZh = String(hit.reason_zh ?? '出站后快判');
      layer = layer || String(hit.layer ?? 'jev');
    }
  }

  const stage = row.stage == null || row.stage === '' ? null : String(row.stage);
  const activity = row.activity == null || row.activity === '' ? null : String(row.activity);
  const path = Array.isArray(row.path)
    ? row.path.map(step => ({
      stage: String(step?.stage || ''),
      status: String(step?.status || 'pending'),
    })).filter(step => step.stage)
    : null;

  return {
    ...participationPolicyFields(row),
    local_id: row.local_id,
    label: String(row.label ?? ''),
    at: row.at,
    trigger: row.trigger ? String(row.trigger) : '',
    judged: row.judged === true,
    probability: row.probability === null || row.probability === undefined ? null : row.probability,
    sampled_permille: row.sampled_permille == null ? null : Math.max(0, Math.min(1000, intOr(row.sampled_permille, 0))),
    intent: row.intent ? String(row.intent) : '',
    outcome,
    outcome_label: String(row.outcome_label ?? ''),
    reason,
    reason_zh: reasonZh,
    layer: layer || null,
    post_bot_next: postBotNext,
    inflight_followup: inflightFollowup,
    pending,
    sent,
    trigger_label: null, // filled by renderer with PARTICIPATION_TRIGGERS
    judge_label: judgeLabel,
    send_label: sendLabel,
    why: reasonZh || (pending ? '…' : '—'),
    layer_label: participationLayerLabel(layer),
    trace_id: row.trace_id == null || row.trace_id === '' ? null : String(row.trace_id),
    revision: row.revision == null ? null : intOr(row.revision, null),
    stage,
    activity,
    path,
    stage_started_at: row.stage_started_at == null ? null : intOr(row.stage_started_at, null),
    updated_at: row.updated_at == null ? null : intOr(row.updated_at, null),
    finished_at: row.finished_at == null ? null : intOr(row.finished_at, null),
  };
}

export function normalizeParticipation(value) {
  const raw = value && typeof value === 'object' ? value : {};
  const groups = (Array.isArray(raw.groups) ? raw.groups : []).flatMap(item => {
    const row = item && typeof item === 'object' ? item : {};
    const localId = intOr(row.local_id, null);
    if (localId === null) return [];
    return [{
      local_id: localId,
      label: String(row.label ?? ''),
      muted_until: intOr(row.muted_until, 0),
      messages: intOr(row.messages, 0),
      replies: intOr(row.replies, 0),
      continues: intOr(row.continues, 0),
      judged: intOr(row.judged, 0),
      judged_passed: intOr(row.judged_passed, 0),
      replies_per_100: Number(row.replies_per_100) || 0,
      continue_share: Number(row.continue_share) || 0,
      judge_pass_rate: Number(row.judge_pass_rate) || 0,
      post_bot_next: row.post_bot_next === true,
      post_bot_armed_at: intOr(row.post_bot_armed_at, 0),
      inflight_followup: row.inflight_followup === true,
      inflight_captured_at: intOr(row.inflight_captured_at, 0),
      memory: normalizeMemoryStatus(row.memory),
    }];
  });
  const reasons = (Array.isArray(raw.reasons) ? raw.reasons : []).flatMap(item => {
    const row = item && typeof item === 'object' ? item : {};
    const reason = resolveParticipationReasonId(row.reason);
    if (!reason) return [];
    const layer = String(row.layer ?? '').trim();
    return [{
      reason,
      reason_zh: String(row.reason_zh ?? reason),
      layer: PARTICIPATION_LAYER_ORDER.includes(layer) ? layer : layer,
    }];
  });
  const decisions = (Array.isArray(raw.decisions) ? raw.decisions : []).flatMap(item => {
    const row = item && typeof item === 'object' ? item : {};
    const localId = intOr(row.local_id, null);
    if (localId === null) return [];
    const base = {
      ...participationPolicyFields(row),
      local_id: localId,
      label: String(row.label ?? ''),
      at: intOr(row.at, 0),
      trigger: row.trigger ? String(row.trigger) : '',
      judged: row.judged === true,
      probability: row.probability === null || row.probability === undefined ? null : intOr(row.probability, null),
      sampled_permille: row.sampled_permille == null ? null : intOr(row.sampled_permille, null),
      intent: row.intent ? String(row.intent) : '',
      outcome: String(row.outcome ?? ''),
      outcome_label: String(row.outcome_label ?? row.outcome ?? ''),
      reason: row.reason == null || row.reason === '' ? null : resolveParticipationReasonId(row.reason),
      reason_zh: row.reason_zh == null || row.reason_zh === '' ? null : String(row.reason_zh),
      layer: row.layer == null || row.layer === '' ? null : String(row.layer),
      post_bot_next: row.post_bot_next === true,
      inflight_followup: row.inflight_followup === true,
      trace_id: row.trace_id == null || row.trace_id === '' ? null : String(row.trace_id),
      revision: row.revision == null ? null : intOr(row.revision, null),
      stage: row.stage == null || row.stage === '' ? null : String(row.stage),
      activity: row.activity == null || row.activity === '' ? null : String(row.activity),
      path: Array.isArray(row.path) ? row.path : null,
      stage_started_at: row.stage_started_at == null ? null : intOr(row.stage_started_at, null),
      updated_at: row.updated_at == null ? null : intOr(row.updated_at, null),
      finished_at: row.finished_at == null ? null : intOr(row.finished_at, null),
    };
    return [decisionStripRow(base, reasons)];
  });
  return {
    available: raw.available === true,
    now: intOr(raw.now, 0),
    groups,
    decisions,
    reasons,
    layers: groupReasonsByLayer(reasons),
    context: normalizeContext(raw.context),
  };
}

// 每次回复带了哪些参考分节、各多大：只有名字、字数和条数，没有正文。
export function normalizeContext(value) {
  return (Array.isArray(value) ? value : []).flatMap(item => {
    const row = item && typeof item === 'object' ? item : {};
    const localId = intOr(row.local_id, null);
    if (localId === null) return [];
    const replies = (Array.isArray(row.replies) ? row.replies : []).map(reply => {
      const r = reply && typeof reply === 'object' ? reply : {};
      return {
        at: intOr(r.at, 0),
        trigger: String(r.trigger ?? ''),
        total: intOr(r.total, 0),
        sections: (Array.isArray(r.sections) ? r.sections : []).map(section => ({
          key: String(section?.key ?? ''),
          label: String(section?.label ?? section?.key ?? ''),
          chars: intOr(section?.chars, 0),
          items: intOr(section?.items, 0),
        })),
      };
    });
    return [{ local_id: localId, label: String(row.label ?? ''), replies }];
  });
}

// 字数写成「1.9k」这种短样子：这里只是让人看出大小，不是记账。
export function shortChars(chars) {
  const n = Math.max(0, Math.trunc(Number(chars) || 0));
  return n >= 1000 ? `${(n / 1000).toFixed(1)}k` : String(n);
}

const CONTEXT_SECTION_COLORS = new Map([
  ['snapshot', 0], ['transcript', 1], ['recall', 2], ['memes', 3],
  ['how', 4], ['turn', 5], ['knowledge', 6],
]);

function contextSectionColor(key) {
  if (CONTEXT_SECTION_COLORS.has(key)) return CONTEXT_SECTION_COLORS.get(key);
  let color = 0;
  for (const character of key) color = (color * 31 + character.codePointAt(0)) % 7;
  return color;
}

// 「上一条回复带了什么」：每个群最近一条，按时间新的在前。
export function contextRows(context) {
  return normalizeContext(context)
    .flatMap(group => group.replies.length ? [{ group, reply: group.replies[0] }] : [])
    .sort((a, b) => b.reply.at - a.reply.at)
    .map(({ group, reply }) => {
      const displayedChars = reply.sections.reduce((sum, section) => sum + Math.max(0, section.chars), 0);
      return {
        localId: group.local_id,
        label: group.label || `群 ${group.local_id}`,
        at: reply.at,
        trigger: reply.trigger,
        total: reply.total,
        displayedChars,
        sections: reply.sections.map(section => ({
          key: section.key,
          color: contextSectionColor(section.key),
          label: section.label || '未命名分节',
          items: Math.max(0, section.items),
          chars: Math.max(0, section.chars),
          count: `${Math.max(0, section.items)} ${section.key === 'transcript' ? '行' : '条'}`,
          share: displayedChars > 0 ? Math.max(0, section.chars) / displayedChars : null,
        })),
      };
    });
}

// 概览的就绪清单：哪一块还没配好，点一下跳到那一页。只看回读视图，不发请求。
export function llmReadiness(current) {
  const view = current && typeof current === 'object' ? current : {};
  const providers = Array.isArray(view.providers) ? view.providers : [];
  const roles = modelRoleValues(view);
  const usable = modelRolePlan(providers, roles.reply, roles.vision, roles.replyRoutes).reply;
  const decide = view.decide && typeof view.decide === 'object' ? view.decide : {};
  const search = view.search && typeof view.search === 'object' ? view.search : {};
  const searchReady = (Array.isArray(search.providers) ? search.providers : []).some(searchProviderReady);
  const auto = view.switches?.auto === true;
  return [
    {
      key: 'model',
      tab: 'channels',
      state: usable ? 'ok' : 'warn',
      text: usable ? '回话模型' : '回话模型：没有可用的回话选择或备用',
    },
    {
      key: 'auto',
      tab: 'gate',
      state: auto ? 'ok' : 'off',
      text: auto ? '自动搭话' : '自动搭话 关',
    },
    {
      key: 'judge',
      tab: 'gate',
      state: !decide.enabled ? 'off' : decide.key_set ? 'ok' : 'warn',
      text: !decide.enabled ? 'Jev 关' : decide.key_set ? 'Jev' : 'Jev：缺密钥',
    },
    {
      key: 'search',
      tab: 'knowledge',
      state: search.enabled !== true ? 'off' : searchReady ? 'ok' : 'warn',
      text: search.enabled !== true ? '联网搜索 关' : searchReady ? '联网搜索' : '联网搜索：没有可用的源',
    },
  ];
}

export function normalizeMemory(memory) {
  if (!Array.isArray(memory)) return [];
  return memory.flatMap(item => {
    const raw = item && typeof item === 'object' ? item : {};
    const localId = intOr(raw.local_id, null);
    if (localId === null) return [];
    return [{
      local_id: localId,
      group: String(raw.group ?? ''),
      id: String(raw.id ?? ''),
      text: String(raw.text ?? ''),
      ...(typeof raw.entry_id === 'string' ? {entry_id:raw.entry_id,entry_revision:raw.entry_revision,topic:raw.topic || '',audience:raw.audience || null} : {}),
      at: intOr(raw.at, 0),
      // 旧记录没有这两个字段，按“普通、不过期”显示。
      importance: intOr(raw.importance, 3),
      expires_at: intOr(raw.expires_at, 0),
      memory_revision: raw.memory_revision == null ? null : intOr(raw.memory_revision, null),
      memory_generation: raw.memory_generation == null ? null : intOr(raw.memory_generation, null),
      knowledge_receipt: typeof raw.knowledge_receipt === 'string' ? raw.knowledge_receipt : null,
      status: raw.status || '',
    }];
  });
}

export function searchKindNeedsKey(kind) {
  return !LLM_SEARCH_FREE_KINDS.includes(String(kind ?? ''));
}

export function normalizeSearchKind(value) {
  const raw = String(value ?? '').trim().toLowerCase();
  if (raw === 'ddg' || raw === 'duck_duck_go') return 'duckduckgo';
  return LLM_SEARCH_KINDS.includes(raw) ? raw : 'bing';
}

export function normalizeSearchProvider(provider = {}) {
  const raw = provider && typeof provider === 'object' ? provider : {};
  return {
    id: String(raw.id ?? ''),
    name: String(raw.name ?? ''),
    kind: normalizeSearchKind(raw.kind),
    base_url: String(raw.base_url ?? raw.endpoint ?? ''),
    enabled: raw.enabled !== false,
    key_set: raw.key_set === true || raw.api_key_set === true,
  };
}

export function searchProviderKey(provider) {
  const raw = provider && typeof provider === 'object' ? provider : {};
  return String(raw.id || NEW_SEARCH_PROVIDER_ID);
}

export function searchProviderLabel(provider) {
  const p = normalizeSearchProvider(provider);
  return p.name.trim() || LLM_SEARCH_KIND_LABELS[p.kind] || p.kind || '未命名搜索源';
}

export function cloneSearchProvider(provider) {
  return { ...normalizeSearchProvider(provider) };
}

export function searchProviderReady(provider) {
  const p = normalizeSearchProvider(provider);
  if (!p.enabled) return false;
  if (searchKindNeedsKey(p.kind) && !p.key_set) return false;
  return true;
}

export function normalizeSearchMode(mode) {
  return mode === 'aggregate' ? 'aggregate' : 'priority';
}

export function searchModeHelp(mode) {
  return normalizeSearchMode(mode) === 'aggregate' ? LLM_SEARCH_AGGREGATE_HELP : LLM_SEARCH_PRIORITY_HELP;
}

/// Runtime primary: selected ready row, else the first ready row.
export function searchActiveIndex(providers, activeId) {
  const list = Array.isArray(providers) ? providers : [];
  const want = String(activeId ?? '');
  if (want) {
    const idx = list.findIndex(p => searchProviderKey(p) === want && searchProviderReady(p));
    if (idx >= 0) return idx;
  }
  return list.findIndex(searchProviderReady);
}

/// Configured slots only; the runtime further limits these by the turn's remaining allowance.
export function searchProviderPlan(providers, activeId, mode, maxUses) {
  const list = Array.isArray(providers) ? providers : [];
  const activeIndex = searchActiveIndex(list, activeId);
  const selected = activeIndex < 0 ? [] : [activeIndex];
  if (normalizeSearchMode(mode) === 'aggregate' && selected.length && searchUses(maxUses, LLM_SEARCH_DEFAULT_USES) > 1) {
    const other = list.findIndex((p, index) => index !== activeIndex && searchProviderReady(p));
    if (other >= 0) selected.push(other);
  }
  return { mode: normalizeSearchMode(mode), activeIndex, selected };
}

export function searchProviderRole(provider, index, plan) {
  const p = normalizeSearchProvider(provider);
  const ready = searchProviderReady(p);
  const { activeIndex } = plan;
  if (p.enabled === false) {
    return { text: '未启用', role: 'off', title: '' };
  }
  if (ready && plan.mode === 'aggregate') {
    if (plan.selected.includes(index)) {
      return { text: index === activeIndex ? '聚合主源' : '参与聚合', role: 'aggregate', title: '按当前次数设置参与查询，实际还受本轮剩余次数限制' };
    }
    return { text: '候选', role: 'candidate', title: '当前设置最多选择两个就绪源，不追加第三家' };
  }
  if (ready && index === activeIndex) {
    return { text: '当前', role: 'active', title: '' };
  }
  if (ready && activeIndex >= 0 && index > activeIndex) {
    return { text: '备用', role: 'standby', title: LLM_SEARCH_ROLE_STANDBY_TITLE };
  }
  if (ready && activeIndex >= 0 && index < activeIndex) {
    return { text: '前序', role: 'prior', title: LLM_SEARCH_ROLE_PRIOR_TITLE };
  }
  if (searchKindNeedsKey(p.kind) && !p.key_set) {
    return { text: '缺密钥', role: 'no-key', title: '' };
  }
  return { text: '未就绪', role: 'not-ready', title: '' };
}

/// Id-stable reorder of draft providers[] (swap with neighbour). Returns new array or null if no-op.
export function moveSearchProviderInList(providers, key, delta) {
  const list = Array.isArray(providers) ? providers.map(cloneSearchProvider) : [];
  const idx = list.findIndex(p => searchProviderKey(p) === key);
  if (idx < 0) return null;
  const next = idx + Number(delta || 0);
  if (!Number.isInteger(next) || next < 0 || next >= list.length || next === idx) return null;
  const row = list[idx];
  list[idx] = list[next];
  list[next] = row;
  return list;
}

function legacySearchProviders(source) {
  const backend = String(source.backend ?? 'off');
  if (!backend || backend === 'off') return [];
  const kind = normalizeSearchKind(backend);
  return [{
    id: 's1',
    name: LLM_SEARCH_KIND_LABELS[kind] || kind,
    kind,
    base_url: String(source.endpoint ?? ''),
    enabled: true,
    key_set: source.key_set === true,
  }];
}

export function normalizeSearch(raw) {
  const source = raw && typeof raw === 'object' ? raw : {};
  const uses = intOr(source.max_uses, LLM_SEARCH_DEFAULT_USES);
  let providers;
  if (Array.isArray(source.providers)) {
    providers = source.providers.slice(0, LLM_MAX_SEARCH_PROVIDERS).map(normalizeSearchProvider);
  } else {
    providers = legacySearchProviders(source).slice(0, LLM_MAX_SEARCH_PROVIDERS);
  }
  let activeId = String(source.active_id ?? '');
  if (activeId && !providers.some(p => p.id === activeId)) activeId = '';
  if (!activeId && providers.length) activeId = providers[0].id || '';
  return {
    enabled: source.enabled === true,
    mode: normalizeSearchMode(source.mode),
    active_id: activeId,
    max_uses: clampSearchUses(uses),
    providers,
  };
}

function clampSearchUses(uses) {
  return Math.min(LLM_SEARCH_MAX_USES, Math.max(LLM_SEARCH_MIN_USES, uses));
}

// 数字输入框清空时 Number('') 是 0，不能当成用户想填 1。
function searchUses(value, fallback) {
  const raw = typeof value === 'string' && value.trim() === '' ? NaN : Number(value);
  return clampSearchUses(Number.isInteger(raw) ? raw : fallback);
}

export function normalizeLearning(raw = {}) {
  return {
    search_enabled: raw?.search_enabled === true,
    public_topics: Array.isArray(raw?.public_topics) ? raw.public_topics.map(String) : [],
    batches_per_scope_hour: raw?.batches_per_scope_hour ?? 6,
    model_attempts_per_hour: raw?.model_attempts_per_hour ?? 24,
    searches_per_hour: raw?.searches_per_hour ?? 6,
  };
}

export function learningIssue(value) {
  if (value.public_topics.length > 32 || new Set(value.public_topics).size !== value.public_topics.length
    || value.public_topics.some(topic => !topic.trim() || topic !== topic.trim() || Array.from(topic).length > 64
      || new TextEncoder().encode(topic).length > 192 || /[\u0000-\u001f\u007f]|:\/\/|^www\./u.test(topic))) return { field: 'learning.public_topics', message: '关注主题最多 32 个，每行 1–64 字，不重复且不含网址。' };
  for (const [key, max, label] of [['batches_per_scope_hour',6,'每群整理批数'],['model_attempts_per_hour',1200,'模型调用上限'],['searches_per_hour',120,'搜索调用上限']]) {
    if (!Number.isInteger(value[key]) || value[key] < 1 || value[key] > max) return { field: `learning.${key}`, message: `${label}请填写 1–${max} 的整数。` };
  }
  return null;
}

export const learningProblem = value => learningIssue(value)?.message || '';

export function llmView(data) {
  const root = data && typeof data === 'object' ? data : null;
  if (!root || !root.config || typeof root.config !== 'object') {
    return {
      ready: false,
      sharedEdit: null,
      enabled: false,
      groupModes: {},
      learning: normalizeLearning(),
      administrators: [],
      switches: { episodic: true, knowledge: true, members: true, auto: false, direct: true, stickers: true },
      providers: [],
      memory: [],
      memoryCleanupPending: false,
      memoryKnobs: normalizeMemoryKnobs(null),
      tools: normalizeTools(null),
      kbStats: normalizeKbStats(null),
      memes: [],
      memeStats: normalizeMemeStats(null),
      packs: [],
      packsErrors: 0,
      knowledgePreferPacks: [],
      captionPreferPacks: [],
      knowledgePreferDocs: [],
      captionPreferDocs: [],
      memberProfiles: [],
      stickerItems: [],
      stickerGallery: normalizeStickerGallery(),
      model: '',
      modelProvider: '',
      visionProvider: '',
      visionModel: '',
      replyRoutes: null,
      plannerRoutes: [],
      routeGroups: null,
      imageGeneration: normalizeImageGeneration(),
      collectImages: false,
      imageExtraHourly: 6,
      pins: [],
      aliases: [],
      wake: normalizeWake(null),
      talk: 50,
      replyTasksPerHour: null,
      search: normalizeSearch(null),
      knowledge: [],
      knowledgeSources: null,
      assistantGroups: [],
      decide: normalizeDecide(null),
      commentLive: false,
      commentGrace: LLM_COMMENT_GRACE_DEFAULT,
      postBotJudgeSecs: POST_BOT_JUDGE_SECS_DEFAULT,
      personas: normalizePersonas(null),
      revision: 0,
      secretRevision: null,
    };
  }
  const llm = root.config.llm && typeof root.config.llm === 'object' ? root.config.llm : {};
  // GET 的回读视图 `llm.providers` 带 base_url/api_key_set；`config.llm.providers`
  // 只是配置快照，不含密封的地址与密钥状态。优先用回读视图。
  const providerSource = Array.isArray(root.llm?.providers)
    ? root.llm.providers
    : (Array.isArray(llm.providers) ? llm.providers : []);
  const providers = providerSource
    .slice(0, LLM_MAX_PROVIDERS)
    .map(normalizeProvider);
  return {
    ready: true,
    sharedEdit: sharedEdit(root),
    localProbe: root.local_probe ?? null,
    localPacks: normalizePacks(root.local_packs).packs,
    enabled: llm.enabled === true,
    groupModes: { ...(llm.group_modes || {}) },
    learning: normalizeLearning(llm.learning),
    administrators: Array.isArray(llm.administrators) ? llm.administrators : [],
    memoryCleanupPending: root.llm?.memory_cleanup_pending === true,
    memoryStamp: root.llm?.memory_stamp || null,
    switches: {
      episodic: llm.episodic !== false,
      knowledge: llm.knowledge !== false,
      members: llm.members !== false,
      auto: llm.auto === true,
      direct: llm.direct !== false,
      stickers: llm.stickers !== false,
    },
    providers,
    memory: normalizeMemory(root.llm?.memory),
    memberProfiles: normalizeMemberProfiles(root.llm?.members),
    stickerItems: normalizeStickers(root.llm?.stickers),
    stickerGallery: normalizeStickerGallery(root.llm?.stickers),
    participation: normalizeParticipation(root.llm?.participation),
    model: String(root.llm?.selection ?? llm.model ?? ''),
    modelProvider: String(llm.model_provider ?? ''),
    visionProvider: String(llm.vision_provider ?? ''),
    visionModel: String(llm.vision_model ?? ''),
    replyRoutes: normalizeModelRoutes(llm.reply_routes, true),
    plannerRoutes: normalizeModelRoutes(llm.planner_routes),
    routeGroups: root.llm?.route_groups ?? null,
    imageGeneration: normalizeImageGeneration(llm.image_generation),
    collectImages: llm.collect_images === true,
    imageExtraHourly: llm.image_extra_hourly ?? 6,
    pins: Array.isArray(llm.pins) ? llm.pins.map(String) : [],
    aliases: Array.isArray(llm.aliases) ? llm.aliases.map(String) : [],
    wake: wakeFromView(root),
    talk: normalizeTalk(llm.talk),
    replyTasksPerHour: normalizeReplyTasksLimit(llm.reply_tasks_per_hour),
    // GET 的回读视图带 key_set；config 快照里没有，不能拿来判断密钥状态。
    search: normalizeSearch(root.llm?.search ?? llm.search),
    knowledge: normalizeKnowledgeDocs(root.llm?.knowledge),
    knowledgeSources: root.llm?.knowledge_sources != null || llm.knowledge_sources != null
      ? normalizeSourceMap(root.llm?.knowledge_sources ?? llm.knowledge_sources) : null,
    packs: normalizePacks(root.llm?.packs).packs,
    packsErrors: normalizePacks(root.llm?.packs).errors,
    knowledgePreferPacks: normalizeKnowledgePreferPacks(
      root.llm?.knowledge_prefer_packs ?? llm.knowledge_prefer_packs,
    ),
    captionPreferPacks: normalizeCaptionPreferPacks(
      root.llm?.caption_prefer_packs ?? llm.caption_prefer_packs,
    ),
    knowledgePreferDocs: normalizeKnowledgePreferDocs(
      root.llm?.knowledge_prefer_docs ?? llm.knowledge_prefer_docs,
    ),
    captionPreferDocs: normalizeCaptionPreferDocs(
      root.llm?.caption_prefer_docs ?? llm.caption_prefer_docs,
    ),
    memoryKnobs: normalizeMemoryKnobs(root.llm?.memory_knobs ?? llm.memory),
    tools: normalizeTools(root.llm?.tools ?? llm.tools),
    kbStats: normalizeKbStats(root.llm?.kb_stats),
    memes: normalizeMemes(root.llm?.memes),
    memeStats: normalizeMemeStats(root.llm?.meme_stats),
    assistantGroups: normalizeAssistantGroups(root.groups),
    decide: decideFromView(root),
    // 开播通知的一句话开关是普通配置字段，回读视图里没有时就落在 config 快照上。
    commentLive: (root.llm?.comment_live ?? llm.comment_live) === true,
    // 等评论的秒数也是普通配置字段，回读视图里没有时就落在 config 快照上。
    commentGrace: clampCommentGrace(root.llm?.comment_grace_secs ?? llm.comment_grace_secs),
    // Existing bounded follow-up window, edited with the shared settings dock.
    postBotJudgeSecs: clampPostBotJudgeSecs(root.llm?.post_bot_judge_secs ?? llm.post_bot_judge_secs),
    personas: normalizePersonas({ ...(root.llm?.personas ?? llm.personas), shared_edit: sharedEdit(root) }),
    revision: intOr(root.revision, 0),
    secretRevision: intOr(root.secret_revision, null),
  };
}

// ---------- 纯函数：联网搜索（多源） ----------

export function searchProviderPayload(provider, key = undefined) {
  const p = normalizeSearchProvider(provider);
  const payload = {
    id: p.id,
    name: p.name.trim() || LLM_SEARCH_KIND_LABELS[p.kind] || p.kind,
    kind: p.kind,
    base_url: p.base_url.trim(),
    enabled: p.enabled === true,
  };
  if (key === null) payload.api_key = '';
  else if (key !== undefined) {
    const apiKey = String(key ?? '').trim();
    if (apiKey) payload.api_key = apiKey;
  }
  return payload;
}

export function searchProvidersPayload(providers, keys = {}) {
  const list = Array.isArray(providers) ? providers : [];
  const lookup = keys instanceof Map ? null : (keys && typeof keys === 'object' ? keys : {});
  return list.map(provider => {
    const keyName = searchProviderKey(provider);
    let key;
    if (keys instanceof Map) key = keys.has(keyName) ? keys.get(keyName) : undefined;
    else if (lookup && Object.prototype.hasOwnProperty.call(lookup, keyName)) key = lookup[keyName];
    else key = undefined;
    return searchProviderPayload(provider, key);
  });
}

// 表单 → PUT /api/notify/llm/search。providers[].api_key 三态：缺省保留 / "" 清空 / 有值替换。
export function searchPatch(view, form = {}) {
  const saved = normalizeSearch(view?.search);
  const providers = Array.isArray(form.providers) ? form.providers : saved.providers;
  const keys = form.keys instanceof Map || (form.keys && typeof form.keys === 'object')
    ? form.keys
    : {};
  const patch = {
    expected_revision: intOr(view?.revision, 0),
    enabled: form.enabled === true,
    mode: normalizeSearchMode(form.mode ?? saved.mode),
    active_id: String(form.activeId ?? form.active_id ?? saved.active_id ?? ''),
    max_uses: searchUses(form.maxUses ?? form.max_uses, saved.max_uses),
    providers: searchProvidersPayload(providers, keys),
  };
  if (Number.isSafeInteger(view?.secretRevision)) patch.expected_secret_revision = view.secretRevision;
  return patch;
}

function searchProvidersEqual(a, b) {
  const shape = list => JSON.stringify((list || []).map(p => {
    const n = normalizeSearchProvider(p);
    return { id: n.id, name: n.name, kind: n.kind, base_url: n.base_url, enabled: n.enabled };
  }));
  return shape(a) === shape(b);
}

function searchKeysDirty(keys) {
  if (keys instanceof Map) return keys.size > 0;
  if (keys && typeof keys === 'object') return Object.keys(keys).length > 0;
  return false;
}

export function searchDirty(saved, form = {}) {
  const base = normalizeSearch(saved);
  const providers = Array.isArray(form.providers) ? form.providers.map(normalizeSearchProvider) : base.providers;
  const activeId = String(form.activeId ?? form.active_id ?? base.active_id ?? '');
  return (form.enabled === true) !== base.enabled
    || normalizeSearchMode(form.mode ?? base.mode) !== base.mode
    || activeId !== base.active_id
    || searchUses(form.maxUses ?? form.max_uses, base.max_uses) !== base.max_uses
    || !searchProvidersEqual(providers, base.providers)
    || searchKeysDirty(form.keys);
}

export function searchFromResponse(result) {
  const root = result && typeof result === 'object' ? result : null;
  const payload = root && root.data && typeof root.data === 'object' && !Array.isArray(root.data)
    ? root.data
    : root;
  if (!payload || !payload.search || typeof payload.search !== 'object') return null;
  return {
    search: normalizeSearch(payload.search),
    ...((sharedEdit(root) ?? sharedEdit(payload)) ? { sharedEdit: sharedEdit(root) ?? sharedEdit(payload) } : {}),
    revision: intOr(payload.revision, null),
    secretRevision: intOr(payload.secret_revision, null),
  };
}

export function searchErrorMessage(error) {
  const profile = botProfileWriteError(error);
  if (profile) return profile;
  const data = error?.body?.data || {};
  if (error?.status === 409 || data.code === 'revision_conflict') {
    return '设置已被其他窗口改动，请重试';
  }
  const message = error?.body?.message || data.message || error?.message || '保存失败，请稍后重试。';
  if (data.code === 'invalid_field' && data.field) return `${message}（${data.field}）`;
  return message;
}

// ---------- 纯函数：知识库 ----------

export function normalizeKnowledgeScope(scope) {
  const raw = scope && typeof scope === 'object' ? scope : {};
  if (raw.all_assistant_groups === true) return { all_assistant_groups: true, local_ids: [] };
  const ids = Array.isArray(raw.local_ids)
    ? raw.local_ids.map(id => intOr(id, null)).filter(id => id !== null)
    : [];
  return { all_assistant_groups: false, local_ids: ids };
}

export function normalizeKnowledgeDoc(doc = {}) {
  const raw = doc && typeof doc === 'object' ? doc : {};
  const scope = normalizeKnowledgeScope(raw.scope);
  return {
    id: String(raw.id ?? ''),
    title: String(raw.title ?? ''),
    filename: String(raw.filename ?? ''),
    created_at: intOr(raw.created_at, 0),
    bytes: intOr(raw.bytes, 0),
    chunk_count: intOr(raw.chunk_count, 0),
    scope,
    scope_summary: String(raw.scope_summary ?? (scope.all_assistant_groups ? '全部助手群' : `${scope.local_ids.length} 个群`)),
    source_pack: String(raw.source_pack ?? '').trim(),
    source_path: String(raw.source_path ?? '').trim(),
    pack_version: String(raw.pack_version ?? '').trim(),
    kind: raw.kind === 'glossary' ? 'glossary' : 'document',
    revision: Math.max(1, intOr(raw.revision, 1)),
    usage: raw.usage && typeof raw.usage === 'object' ? normalizeSourceUsage(raw.usage) : null,
  };
}

/** Provenance badge for knowledge list — never rewrite the title. */
export function knowledgeProvenanceLabel(doc) {
  const pack = String(doc?.source_pack ?? '').trim();
  if (!pack) return '';
  const version = String(doc?.pack_version ?? '').trim();
  return version ? `包:${pack} / ${version}` : `包:${pack}`;
}

export function normalizeKnowledgeDocs(raw) {
  const list = Array.isArray(raw)
    ? raw
    : (Array.isArray(raw?.docs) ? raw.docs : []);
  return list.map(normalizeKnowledgeDoc).filter(doc => doc.id);
}

export function normalizeAssistantGroups(groups) {
  if (!Array.isArray(groups)) return [];
  return groups.flatMap(item => {
    const raw = item && typeof item === 'object' ? item : {};
    const localId = intOr(raw.local_id, null);
    if (localId === null) return [];
    // Design D3: picker = assistant && enabled && present && active.
    if (raw.assistant !== true || raw.enabled !== true || raw.present !== true || raw.active !== true) {
      return [];
    }
    const name = String(raw.name ?? raw.label ?? '').trim();
    return [{
      local_id: localId,
      label: name || `群 ${localId}`,
      enabled: true,
      present: true,
      active: true,
    }];
  });
}

export function knowledgeUploadPath(filename, title = '', scope = 'all') {
  const params = new URLSearchParams();
  params.set('filename', String(filename ?? ''));
  if (title) params.set('title', String(title));
  params.set('scope', String(scope || 'all'));
  return `${LLM_KNOWLEDGE_PATH}?${params.toString()}`;
}

export function knowledgeDeletePath(id) {
  return `${LLM_KNOWLEDGE_PATH}/${encodeURIComponent(String(id ?? ''))}`;
}

export function knowledgeClientReject(file) {
  if (!file) return LLM_KNOWLEDGE_REJECT;
  const name = String(file.name ?? '').toLowerCase();
  if (!name.endsWith('.md') && !name.endsWith('.txt')) return LLM_KNOWLEDGE_REJECT;
  if (Number(file.size) > LLM_KNOWLEDGE_MAX_BYTES) return LLM_KNOWLEDGE_REJECT;
  return '';
}

export function knowledgeScopeQuery(scopeAll, localIds) {
  if (scopeAll) return 'all';
  const ids = (Array.isArray(localIds) ? localIds : [])
    .map(id => intOr(id, null))
    .filter(id => id !== null);
  return ids.length ? ids.join(',') : 'all';
}

export function knowledgeErrorMessage(error) {
  const profile = botProfileWriteError(error);
  if (profile) return profile;
  const body = error?.body && typeof error.body === 'object' ? error.body : {};
  const data = body.data && typeof body.data === 'object' ? body.data : {};
  const code = data.code || body.code;
  if (code === 'too_large' || code === 'bad_ext' || code === 'empty' || code === 'not_utf8') {
    return LLM_KNOWLEDGE_REJECT;
  }
  return body.message || data.message || error?.message || '上传失败，请稍后重试。';
}

// ---------- 纯函数：本地知识包 ----------

export function packFileSelectable(file) {
  const raw = file && typeof file === 'object' ? file : {};
  const skip = String(raw.skip_reason ?? '').trim();
  return raw.uploadable === true && !skip;
}

export function normalizePackFile(file = {}) {
  const raw = file && typeof file === 'object' ? file : {};
  const skip = String(raw.skip_reason ?? '').trim();
  const uploadable = raw.uploadable === true;
  return {
    path: String(raw.path ?? '').trim(),
    title: String(raw.title ?? '').trim(),
    bytes: intOr(raw.bytes, 0),
    uploadable,
    priority: intOr(raw.priority, 0),
    suggested_scope: String(raw.suggested_scope ?? '').trim(),
    skip_reason: skip,
    selectable: uploadable && !skip,
  };
}

export function normalizePack(pack = {}) {
  const raw = pack && typeof pack === 'object' ? pack : {};
  const files = (Array.isArray(raw.files) ? raw.files : []).map(normalizePackFile)
    .filter(file => file.path)
    .sort((a, b) => (b.priority - a.priority) || a.path.localeCompare(b.path));
  const id = String(raw.id ?? '').trim();
  return {
    id,
    title: String(raw.title ?? '').trim() || id,
    version: String(raw.version ?? '0').trim() || '0',
    description: String(raw.description ?? '').trim(),
    tags: Array.isArray(raw.tags) ? raw.tags.map(tag => String(tag ?? '').trim()).filter(Boolean) : [],
    suggested_scope: String(raw.suggested_scope ?? '').trim(),
    attribution: String(raw.attribution ?? '').trim(),
    file_count: intOr(raw.file_count, files.length),
    uploadable_count: intOr(raw.uploadable_count, files.filter(file => file.selectable).length),
    files,
  };
}

export function normalizePacks(raw) {
  const list = Array.isArray(raw)
    ? raw
    : (Array.isArray(raw?.packs) ? raw.packs : []);
  const packs = list.map(normalizePack).filter(pack => pack.id);
  packs.sort((a, b) => a.id.localeCompare(b.id));
  const errors = intOr(raw?.errors, 0);
  return { packs, errors: errors < 0 ? 0 : errors };
}

/** Default-checked paths: selectable files, higher priority first. */
export function defaultPackSelection(pack) {
  const files = Array.isArray(pack?.files) ? pack.files : [];
  return files.filter(packFileSelectable).map(file => file.path);
}

export function packImportPayload(packId, paths, scope = 'all') {
  const ids = (Array.isArray(paths) ? paths : [])
    .map(path => String(path ?? '').trim())
    .filter(Boolean);
  return {
    pack_id: String(packId ?? '').trim(),
    paths: ids,
    scope: String(scope || 'all'),
  };
}

export function packImportSummary(result) {
  const raw = result && typeof result === 'object' ? result : {};
  const imported = Array.isArray(raw.imported) ? raw.imported : [];
  const skipped = Array.isArray(raw.skipped) ? raw.skipped : [];
  const ok = imported.filter(item => item?.ok !== false).length;
  const skip = skipped.length + imported.filter(item => item?.ok === false).length;
  if (!ok && !skip) return '没有可导入的文件。';
  if (skip) return `已导入 ${ok} 个，跳过 ${skip} 个。`;
  return `已导入 ${ok} 个。`;
}

export function packsErrorMessage(error) {
  const body = error?.body && typeof error.body === 'object' ? error.body : {};
  const data = body.data && typeof body.data === 'object' ? body.data : {};
  return body.message || data.message || error?.message || '知识包导入失败，请稍后重试。';
}

// ---------- 纯函数：接话【频道知识】pack 优选 ----------

/** Trim, drop empty, dedupe preserving order; cap 32 ids × 64 chars (matches backend). */
export function normalizeKnowledgePreferPacks(raw) {
  const list = Array.isArray(raw) ? raw : [];
  const out = [];
  const seen = new Set();
  for (const item of list) {
    const trimmed = String(item ?? '').trim();
    if (!trimmed) continue;
    const clipped = [...trimmed].slice(0, LLM_KNOWLEDGE_PREFER_ID_CHARS).join('');
    if (seen.has(clipped)) continue;
    seen.add(clipped);
    out.push(clipped);
    if (out.length >= LLM_KNOWLEDGE_PREFER_MAX) break;
  }
  return out;
}

/** Prefer ids in config that are not present in the local packs list (弱提示「未导入」). */
export function knowledgePreferMissing(prefer, packs) {
  const preferIds = normalizeKnowledgePreferPacks(prefer);
  const have = new Set(
    (Array.isArray(packs) ? packs : []).map(pack => String(pack?.id ?? '').trim()).filter(Boolean),
  );
  return preferIds.filter(id => !have.has(id));
}

/**
 * Preserve previous config order for still-checked ids; append newly checked
 * in appendOrder (DOM / packs-list order). Matches backend pin/prefer order.
 */
export function mergeKnowledgePreferOrder(previous, checkedIds, appendOrder = []) {
  const checked = new Set(normalizeKnowledgePreferPacks(checkedIds));
  const out = [];
  for (const id of normalizeKnowledgePreferPacks(previous)) {
    if (checked.has(id)) {
      out.push(id);
      checked.delete(id);
    }
  }
  for (const id of normalizeKnowledgePreferPacks(appendOrder)) {
    if (checked.has(id)) {
      out.push(id);
      checked.delete(id);
    }
  }
  for (const id of checked) out.push(id);
  return normalizeKnowledgePreferPacks(out);
}

/** Opt-in PATCH field: omit when caller does not pass prefer (deep-merge keeps stored). */
export function knowledgePreferPacksPatch(form, fallback = null) {
  if (form === undefined || form === null) {
    return normalizeKnowledgePreferPacks(fallback);
  }
  return normalizeKnowledgePreferPacks(form);
}

export function knowledgePreferPacksMatches(patchList, savedList) {
  const left = normalizeKnowledgePreferPacks(patchList);
  const right = normalizeKnowledgePreferPacks(savedList);
  if (left.length !== right.length) return false;
  return left.every((id, i) => id === right[i]);
}

// ---------- 纯函数：开播附句【企划参考】pack 优选（独立于接话优选） ----------
// Sanitize / order / missing share the same caps as knowledge prefer (32×64).

export function normalizeCaptionPreferPacks(raw) {
  return normalizeKnowledgePreferPacks(raw);
}

export function captionPreferMissing(prefer, packs) {
  return knowledgePreferMissing(prefer, packs);
}

export function mergeCaptionPreferOrder(previous, checkedIds, appendOrder = []) {
  return mergeKnowledgePreferOrder(previous, checkedIds, appendOrder);
}

export function captionPreferPacksPatch(form, fallback = null) {
  if (form === undefined || form === null) {
    return normalizeCaptionPreferPacks(fallback);
  }
  return normalizeCaptionPreferPacks(form);
}

export function captionPreferPacksMatches(patchList, savedList) {
  return knowledgePreferPacksMatches(patchList, savedList);
}

// ---------- 纯函数：上传文档优选（独立于 pack 优选；同一套 sanitize 上限） ----------

export function normalizeKnowledgePreferDocs(raw) {
  return normalizeKnowledgePreferPacks(raw);
}

export function normalizeCaptionPreferDocs(raw) {
  return normalizeKnowledgePreferPacks(raw);
}

/** Prefer doc ids in config that are not present in the current knowledge list(). */
export function knowledgePreferDocsMissing(prefer, docs) {
  const preferIds = normalizeKnowledgePreferDocs(prefer);
  const have = new Set(
    (Array.isArray(docs) ? docs : []).map(doc => String(doc?.id ?? '').trim()).filter(Boolean),
  );
  return preferIds.filter(id => !have.has(id));
}

export function captionPreferDocsMissing(prefer, docs) {
  return knowledgePreferDocsMissing(prefer, docs);
}

export function mergeKnowledgePreferDocsOrder(previous, checkedIds, appendOrder = []) {
  return mergeKnowledgePreferOrder(previous, checkedIds, appendOrder);
}

export function mergeCaptionPreferDocsOrder(previous, checkedIds, appendOrder = []) {
  return mergeKnowledgePreferOrder(previous, checkedIds, appendOrder);
}

export function knowledgePreferDocsPatch(form, fallback = null) {
  if (form === undefined || form === null) {
    return normalizeKnowledgePreferDocs(fallback);
  }
  return normalizeKnowledgePreferDocs(form);
}

export function captionPreferDocsPatch(form, fallback = null) {
  if (form === undefined || form === null) {
    return normalizeCaptionPreferDocs(fallback);
  }
  return normalizeCaptionPreferDocs(form);
}

export function knowledgePreferDocsMatches(patchList, savedList) {
  return knowledgePreferPacksMatches(patchList, savedList);
}

export function captionPreferDocsMatches(patchList, savedList) {
  return knowledgePreferPacksMatches(patchList, savedList);
}


// ---------- 纯函数：上下文与长期记忆设置 ----------

function clampInt(value, min, max, fallback) {
  if (value === undefined || value === null || (typeof value === 'string' && value.trim() === '')) {
    return fallback;
  }
  const n = Number(value);
  if (!Number.isFinite(n)) return fallback;
  return Math.min(max, Math.max(min, Math.round(n)));
}

export function normalizeMemoryKnobs(raw) {
  const source = raw && typeof raw === 'object' ? raw : {};
  const d = LLM_MEMORY_DEFAULTS;
  return {
    short_turns: clampInt(source.short_turns, 1, 24, d.short_turns),
    short_chars: clampInt(source.short_chars, 512, 16384, d.short_chars),
    idle_secs: clampInt(source.idle_secs, 60, 86400, d.idle_secs),
    room_lines: clampInt(source.room_lines, 6, 40, d.room_lines),
    room_chars: clampInt(source.room_chars, 800, 4000, d.room_chars),
    episodes_per_group: clampInt(source.episodes_per_group, 1, 200, d.episodes_per_group),
    episodes_total: clampInt(source.episodes_total, 1, 1000, d.episodes_total),
    importance_default: clampInt(source.importance_default, 1, 5, d.importance_default),
    fresh_half_days: clampInt(source.fresh_half_days, 1, 365, d.fresh_half_days),
  };
}

export function normalizeMemoryStatus(raw) {
  const source = raw && typeof raw === 'object' ? raw : {};
  return {
    at: intOr(source.at, 0),
    outcome: ['running', 'ok', 'failed'].includes(source.outcome) ? source.outcome : null,
    episodes: Math.max(0, intOr(source.episodes, 0)),
    members: Math.max(0, intOr(source.members, 0)),
    pending: Math.max(0, intOr(source.pending, 0)),
  };
}

export function memoryStatusLine(status) {
  const s = normalizeMemoryStatus(status);
  if (s.outcome === 'running') return '正在整理群聊';
  if (s.outcome === 'ok') return `已整理 ${s.episodes} 条群里的事 · ${s.members} 份群友备注`;
  if (s.outcome === 'failed') return '上次整理未完成，稍后自动重试';
  return `已积累 ${s.pending} 条新消息`;
}

// ---------- 纯函数：知识库工具 kb_search（tool registry light panel） ----------

/** View shape for llm.tools — kb_max_uses is the resolved budget (0→1, cap 2); meme knobs default off. */
export function normalizeTools(raw) {
  const source = raw && typeof raw === 'object' ? raw : {};
  let uses = Number(source.kb_max_uses);
  if (!Number.isFinite(uses) || uses <= 0) uses = LLM_KB_TOOLS_DEFAULTS.kb_max_uses;
  uses = Math.min(2, Math.max(1, Math.round(uses)));
  return {
    kb_search_enabled: source.kb_search_enabled === true,
    kb_max_uses: uses,
    meme_glossary_enabled: source.meme_glossary_enabled === undefined ? LLM_MEME_TOOLS_DEFAULTS.meme_glossary_enabled : source.meme_glossary_enabled === true,
    meme_lookup_enabled: source.meme_lookup_enabled === true,
  };
}

/** Process-local kb_search counters from GET llm.kb_stats (restart clears). */
export function normalizeKbStats(raw) {
  const source = raw && typeof raw === 'object' ? raw : {};
  const n = (value) => {
    const num = Number(value);
    return Number.isFinite(num) && num >= 0 ? Math.floor(num) : 0;
  };
  return { ok: n(source.ok), empty: n(source.empty), fail: n(source.fail) };
}

/** Process-local meme_lookup counters from GET llm.meme_stats (restart clears). */
export function normalizeMemeStats(raw) {
  const source = raw && typeof raw === 'object' ? raw : {};
  const n = (value) => {
    const num = Number(value);
    return Number.isFinite(num) && num >= 0 ? Math.floor(num) : 0;
  };
  return { ok: n(source.ok), empty: n(source.empty), fail: n(source.fail) };
}

export function normalizeMeme(entry = {}) {
  const raw = entry && typeof entry === 'object' ? entry : {};
  const scope = normalizeKnowledgeScope(raw.scope);
  return {
    id: String(raw.id ?? ''),
    term: String(raw.term ?? ''),
    meaning: String(raw.meaning ?? ''),
    how_to_reply: String(raw.how_to_reply ?? ''),
    scope,
    scope_summary: String(raw.scope_summary ?? (scope.all_assistant_groups ? '全部助手群' : `${scope.local_ids.length} 个群`)),
    enabled: raw.enabled !== false,
    updated_at: intOr(raw.updated_at, 0),
    hit_count: Math.max(0, intOr(raw.hit_count, 0)),
    last_hit_at: Math.max(0, intOr(raw.last_hit_at, 0)),
  };
}

export function normalizeMemes(raw) {
  const list = Array.isArray(raw)
    ? raw
    : (Array.isArray(raw?.memes) ? raw.memes : []);
  return list.map(normalizeMeme).filter(entry => entry.id);
}

export function memeDeletePath(id) {
  return `${LLM_MEME_PATH}/${encodeURIComponent(String(id ?? ''))}`;
}

export function memeSaveBody(form = {}) {
  const source = form && typeof form === 'object' ? form : {};
  const term = String(source.term ?? '').trim();
  const meaning = String(source.meaning ?? '').trim();
  const how = String(source.how_to_reply ?? '').trim();
  const scope = String(source.scope ?? 'all').trim() || 'all';
  const enabled = source.enabled !== false;
  return {
    term,
    meaning,
    how_to_reply: how,
    scope,
    enabled,
  };
}

export function memeBulkBody(form = {}) {
  return { text: String(form.text ?? ''), scope: String(form.scope ?? 'all').trim() };
}

export function memeBulkProblem(form = {}) {
  const body = memeBulkBody(form);
  if (!body.text.trim()) return '请粘贴梗词，每行一个。';
  if (!body.scope) return '请至少选择一个助手群。';
  if (body.text.split(/\r?\n/).filter(line => line.trim()).length > 100 || new TextEncoder().encode(body.text).length > 16384) return '一次最多粘贴 100 行、16 KiB。';
  return '';
}

export function memeBulkResultText(result = {}) {
  const errors = Array.isArray(result.errors) ? result.errors : [];
  const title = `新增 ${Math.max(0, intOr(result.created, 0))} 条 · 更新 ${Math.max(0, intOr(result.updated, 0))} 条${errors.length ? ` · ${errors.length} 行未导入` : ''}`;
  return [title, ...errors.map(error => `第 ${intOr(error.line, 0)} 行：${String(error.message ?? '')}`)].join('\n');
}

export function memeClientReject(form = {}) {
  const body = memeSaveBody(form);
  if (!body.term) return '请填写梗词。';
  if (!body.meaning) return '请填写短义。';
  return '';
}

export function memeErrorMessage(error) {
  const body = error?.body && typeof error.body === 'object' ? error.body : {};
  const data = body.data && typeof body.data === 'object' ? body.data : {};
  const message = body.message || data.message || error?.message || '梗词表保存失败，请稍后重试。';
  if (data.field) return `${message}（${data.field}）`;
  return message;
}

/** Quiet one-liner for meme_lookup soak counters. */
export function memeStatsLine(stats) {
  const s = normalizeMemeStats(stats);
  return `命中 ${s.ok} · 空 ${s.empty} · 失败 ${s.fail}`;
}

/** PUT body for config.llm.tools — toggles only; omit unused so deep-merge keeps kb_max_uses / search. */
export function toolsPatch(form = {}, fallback = null) {
  const base = normalizeTools(fallback);
  const source = form && typeof form === 'object' ? form : {};
  const kbEnabled = source.kb_search_enabled === undefined
    ? base.kb_search_enabled
    : source.kb_search_enabled === true;
  const glossary = source.meme_glossary_enabled === undefined
    ? base.meme_glossary_enabled
    : source.meme_glossary_enabled === true;
  const lookup = source.meme_lookup_enabled === undefined
    ? base.meme_lookup_enabled
    : source.meme_lookup_enabled === true;
  return {
    kb_search_enabled: kbEnabled,
    meme_glossary_enabled: glossary,
    meme_lookup_enabled: lookup,
  };
}

export function toolsMatches(patch, saved) {
  const left = toolsPatch(patch, null);
  const right = normalizeTools(saved);
  return left.kb_search_enabled === right.kb_search_enabled
    && left.meme_glossary_enabled === right.meme_glossary_enabled
    && left.meme_lookup_enabled === right.meme_lookup_enabled;
}

/** Quiet one-liner: resolved uses + soak-ish counters. */
export function kbToolsMetaLine(tools, stats) {
  const t = normalizeTools(tools);
  const s = normalizeKbStats(stats);
  return `每轮最多 ${t.kb_max_uses} 次 · 命中 ${s.ok} · 空 ${s.empty} · 失败 ${s.fail}`;
}


export function memoryKnobsPatch(form = {}, fallback = null) {
  const base = normalizeMemoryKnobs(fallback);
  const source = form && typeof form === 'object' ? form : {};
  const merged = {};
  for (const key of Object.keys(LLM_MEMORY_DEFAULTS)) merged[key] = source[key] ?? base[key];
  return normalizeMemoryKnobs(merged);
}

export function memoryKnobsMatches(patch, saved) {
  if (!patch || typeof patch !== 'object') return true;
  if (!saved || typeof saved !== 'object') return false;
  return JSON.stringify(normalizeMemoryKnobs(patch)) === JSON.stringify(normalizeMemoryKnobs(saved));
}

// ---------- 纯函数：接话判定 ----------

// 界面上是 0–100 的百分比滑杆，线上是 0–1000 的千分数。两边都先夹再取整，
// 手改 DOM 或旧配置里的越界值不会把判定阈值带出范围。
export function clampDecideConfidence(value, fallback = LLM_DECIDE_DEFAULT_CONFIDENCE) {
  if (value === undefined || value === null || (typeof value === 'string' && value.trim() === '')) return fallback;
  const n = Number(value);
  if (!Number.isFinite(n)) return fallback;
  return Math.min(LLM_DECIDE_MAX_CONFIDENCE, Math.max(LLM_DECIDE_MIN_CONFIDENCE, Math.round(n)));
}

export function clampCommentGrace(value, fallback = LLM_COMMENT_GRACE_DEFAULT) {
  if (value === undefined || value === null || (typeof value === 'string' && value.trim() === '')) return fallback;
  const n = Number(value);
  if (!Number.isFinite(n)) return fallback;
  return Math.min(LLM_COMMENT_GRACE_MAX, Math.max(LLM_COMMENT_GRACE_MIN, Math.round(n)));
}

export function clampDecidePerHour(value, fallback = LLM_DECIDE_DEFAULT_PER_HOUR) {
  if (value === undefined || value === null || (typeof value === 'string' && value.trim() === '')) return fallback;
  const n = Number(value);
  if (!Number.isFinite(n)) return fallback;
  return Math.min(LLM_DECIDE_MAX_PER_HOUR, Math.max(LLM_DECIDE_MIN_PER_HOUR, Math.round(n)));
}

export function normalizeDecide(raw) {
  const source = raw && typeof raw === 'object' ? raw : {};
  return {
    enabled: source.enabled === true,
    endpoint: String(source.endpoint ?? '').trim(),
    model: source.model === undefined ? LLM_DECIDE_DEFAULT_MODEL : String(source.model).trim(),
    confidence_permille: clampDecideConfidence(source.confidence_permille),
    per_hour: source.per_hour === 0 ? LLM_DECIDE_DEFAULT_PER_HOUR : clampDecidePerHour(source.per_hour),
    hourly_limit_enabled: source.hourly_limit_enabled !== false,
    style: decideStyle(source.style),
    key_set: source.key_set === true,
  };
}

export function decideFromView(root) {
  // GET 的回读视图带 key_set；config 快照里没有，不能拿来判断密钥状态。
  return normalizeDecide(root?.llm?.decide ?? root?.config?.llm?.decide);
}

export function decideFromResponse(result) {
  const root = result && typeof result === 'object' ? result : null;
  const payload = root && root.data && typeof root.data === 'object' && !Array.isArray(root.data)
    ? root.data
    : root;
  if (!payload || !payload.decide || typeof payload.decide !== 'object') return null;
  return {
    decide: normalizeDecide(payload.decide),
    ...((sharedEdit(root) ?? sharedEdit(payload)) ? { sharedEdit: sharedEdit(root) ?? sharedEdit(payload) } : {}),
    revision: intOr(payload.revision, null),
    secretRevision: intOr(payload.secret_revision, null),
  };
}

export function decidePercent(permille) {
  return Math.round(clampDecideConfidence(permille) / 10);
}

export function decidePermille(percent, fallback = LLM_DECIDE_DEFAULT_CONFIDENCE) {
  if (percent === undefined || percent === null || (typeof percent === 'string' && percent.trim() === '')) {
    return fallback;
  }
  return clampDecideConfidence(Number(percent) * 10, fallback);
}

// 表单字段可以只给一部分：保存路径总是给全，纯函数调用则从已保存值回落。
/** Only the two known shapes; anything else (older records, typos) is chat. */
export function decideStyle(value) {
  return value === 'typesafe' ? 'typesafe' : 'chat';
}

function decideFormValues(form = {}, saved = undefined) {
  const base = normalizeDecide(saved);
  const confidence = form.confidencePermille !== undefined
    ? clampDecideConfidence(form.confidencePermille, base.confidence_permille)
    : decidePermille(form.threshold, base.confidence_permille);
  return {
    enabled: form.enabled === undefined ? base.enabled : form.enabled === true,
    endpoint: form.endpoint === undefined ? base.endpoint : String(form.endpoint).trim(),
    model: form.model === undefined ? base.model : String(form.model).trim(),
    confidence_permille: confidence,
    per_hour: clampDecidePerHour(form.perHour, base.per_hour),
    hourly_limit_enabled: form.hourlyLimitEnabled === undefined ? base.hourly_limit_enabled : form.hourlyLimitEnabled === true,
    style: form.style === undefined ? base.style : decideStyle(form.style),
  };
}

export function decidePatch(view, form = {}) {
  const patch = {
    expected_revision: intOr(view?.revision, 0),
    ...decideFormValues(form, view?.decide),
  };
  // 没有 secret_revision 的旧视图不发这个字段；Number(null) 是 0，不能直接 intOr。
  if (Number.isSafeInteger(view?.secretRevision)) patch.expected_secret_revision = view.secretRevision;
  // api_key 三态：字段不出现 = 保留；空串 = 清空；有值 = 替换。
  // 输入框被碰过但内容为空时，readDecideForm 会显式给 apiKey: ''。
  if (form.apiKey !== undefined && form.apiKey !== null) {
    patch.api_key = String(form.apiKey).trim();
  } else if (form.clearKey === true) {
    patch.api_key = '';
  }
  return patch;
}

export function decideDirty(saved, form = {}, keyTouched = false) {
  const base = normalizeDecide(saved);
  const values = decideFormValues(form, saved);
  return values.enabled !== base.enabled
    || values.endpoint !== base.endpoint
    || values.model !== base.model
    || decidePercent(values.confidence_permille) !== decidePercent(base.confidence_permille)
    || values.per_hour !== base.per_hour
    || values.hourly_limit_enabled !== base.hourly_limit_enabled
    || values.style !== base.style
    || keyTouched
    || form.apiKey !== undefined
    || form.clearKey === true;
}

export function decideErrorMessage(error) {
  const profile = botProfileWriteError(error);
  if (profile) return profile;
  const data = error?.body?.data || {};
  if (error?.status === 409 || data.code === 'revision_conflict') {
    const current = intOr(data.current_revision, null);
    const suffix = current === null ? '' : `（服务器版本 ${current}）`;
    return `判定设置已被其他页面改过${suffix}，草稿已保留，请核对后重试。`;
  }
  const message = error?.body?.message || data.message || error?.message || '保存失败，稍后再试。';
  if (data.code === 'invalid_field' && data.field) return `${message}（${data.field}）`;
  return message;
}

// 保存时只送三态字段：新增行必须带 id:'' 由服务端发号；已有行带原 id。
// base_url 对已有行留空 = 不修改；新增行显式空串。api_key 只在本次输入了值时才出现。
export function providerPayload(provider, key = '') {
  const p = normalizeProvider(provider);
  const payload = {
    id: p.id,
    name: p.name.trim(),
    protocol: p.protocol,
    auth: p.auth,
    thinking_format: p.thinking_format,
    models: p.models.map(modelPayload),
  };
  if (p.base_url.trim() || !p.id) payload.base_url = p.base_url.trim();
  if (key === null) payload.api_key = '';
  else {
    const apiKey = String(key ?? '').trim();
    if (apiKey) payload.api_key = apiKey;
  }
  return payload;
}

export function providersPayload(providers, keys = {}) {
  const list = Array.isArray(providers) ? providers : [];
  const lookup = keys instanceof Map ? null : (keys && typeof keys === 'object' ? keys : {});
  return list.map(provider => {
    const key = keys instanceof Map ? keys.get(providerKey(provider)) : lookup[providerKey(provider)];
    return providerPayload(provider, key);
  });
}

export function providerTableAfterDelete(providers, id) {
  return (Array.isArray(providers) ? providers : []).filter(provider => normalizeProvider(provider).id !== id);
}

// PUT 响应已经带回完整提供商列表；直接回读，不再额外 GET 一次。
export function providerFromResponse(result) {
  const root = result && typeof result === 'object' ? result : null;
  const payload = root && root.data && typeof root.data === 'object' && !Array.isArray(root.data)
    ? root.data
    : root;
  if (!payload || !Array.isArray(payload.providers)) return null;
  return {
    providers: payload.providers.map(normalizeProvider),
    ...((sharedEdit(root) ?? sharedEdit(payload)) ? { sharedEdit: sharedEdit(root) ?? sharedEdit(payload) } : {}),
    revision: intOr(payload.revision, null),
    secretRevision: intOr(payload.secret_revision, null),
  };
}

export function providerErrorMessage(error) {
  const profile = botProfileWriteError(error);
  if (profile) return profile;
  const body = error && error.body && typeof error.body === 'object' ? error.body : {};
  const data = body.data && typeof body.data === 'object' ? body.data : {};
  if (error?.status === 409 || data.code === 'revision_conflict') {
    const current = intOr(data.current_revision, null);
    return current === null
      ? '提供商列表已在另一个页签更新，正在重新读取…'
      : `提供商列表已在另一个页签更新（服务器版本 ${current}），正在重新读取…`;
  }
  return body.message || data.message || error?.message || '保存失败，请稍后重试。';
}

// ---------- 获取可用模型（只读探测） ----------

// 探测请求沿用已保存的 id / 地址 / Key 兜底规则：没有 id 才必须带齐地址和 Key。
export function providerProbeBody(provider, key = null) {
  const p = normalizeProvider(provider);
  const body = {
    base_url: p.base_url.trim(),
    protocol: p.protocol,
    auth: p.auth,
  };
  if (p.id) body.id = p.id;
  const apiKey = String(key ?? '').trim();
  if (apiKey) body.api_key = apiKey;
  return body;
}

// 只取 {id,name}，按 id 去重、保序；服务端最多回 500 条，这里再兜一次底。
export function parseModelCatalog(result) {
  const root = result && typeof result === 'object' ? result : {};
  const payload = root.data && typeof root.data === 'object' && !Array.isArray(root.data) ? root.data : root;
  const list = Array.isArray(payload?.models) ? payload.models : [];
  const seen = new Set();
  const models = [];
  for (const item of list) {
    const raw = typeof item === 'string' ? { id: item, name: item } : item;
    const id = String(raw?.id ?? '').trim();
    if (!id || seen.has(id)) continue;
    seen.add(id);
    models.push({ id, name: String(raw?.name ?? '').trim() || id });
    if (models.length >= 500) break;
  }
  return models;
}

export function filterModelCatalog(models, query) {
  const list = Array.isArray(models) ? models : [];
  const needle = String(query ?? '').trim().toLowerCase();
  if (!needle) return list.slice();
  return list.filter(model => model.id.toLowerCase().includes(needle) || model.name.toLowerCase().includes(needle));
}

// 把勾选的目录项追加到模型表：跳过空 id 与已存在的 id，最多 8 个。
export function mergeSelectedModels(models, selected, limit = LLM_MAX_MODELS) {
  const next = (Array.isArray(models) ? models : []).map(normalizeModel);
  const ids = new Set(next.map(model => model.id).filter(Boolean));
  let added = 0;
  let skipped = 0;
  let limited = 0;
  for (const item of Array.isArray(selected) ? selected : []) {
    const raw = typeof item === 'string' ? { id: item } : item;
    const id = String(raw?.id ?? '').trim();
    if (!id || ids.has(id)) {
      skipped += 1;
      continue;
    }
    if (next.length >= limit) {
      limited += 1;
      continue;
    }
    ids.add(id);
    next.push(normalizeModel({ id, name: String(raw?.name ?? '').trim() || id }));
    added += 1;
  }
  return { models: next, added, skipped, limited };
}

export function modelCatalogErrorMessage(error) {
  const body = error && error.body && typeof error.body === 'object' ? error.body : {};
  const data = body.data && typeof body.data === 'object' ? body.data : {};
  if (error?.status === 401 || error?.status === 403 || data.code === 'models_unauthorized') {
    return '这个 Key 被提供方拒绝了';
  }
  if (data.code === 'models_unreachable' || error?.status === 502) {
    return '连不上这个地址';
  }
  if (error?.status === 400) {
    return data.message || body.message || '先填 API 地址与密钥，再获取可用模型。';
  }
  if (!error?.status) return '连不上这个地址';
  return body.message || error?.message || '获取可用模型失败，请稍后重试。';
}

// Legacy words are read only; canonical writes use one continuous integer.
export function normalizeTalk(value) {
  if (Number.isInteger(value) && value >= 0 && value <= 100) return value;
  return ({ quiet: 25, normal: 50, chatty: 100 })[value] ?? 50;
}

export function normalizeReplyTasksLimit(value) {
  return Number.isInteger(value) && value >= 1 && value <= 600 ? value : null;
}

export function talkHelpLine(value, auto = true, judge = true) {
  if (!auto) return '未 @ 的群消息已关闭；只回应 @ 和引用它的消息，插话意愿会保留。';
  if (normalizeTalk(value) === 0) return judge
    ? '不主动插话；叫到它或接着聊时，仍由 Jev 判断是否回应。'
    : '不主动插话；启用接话判定后，才能识别未 @ 的点名与续话。';
  return '只调节主动加入别人聊天的意愿；群里越忙、最近回复越密，插话机会越低。点名和接着聊单独判断。';
}

function formInteger(value) {
  if (typeof value === 'string' && !value.trim()) return NaN;
  return Number(value);
}

export function llmPatch(input) {
  const source = input && typeof input === 'object' ? input : {};
  const switches = source.switches && typeof source.switches === 'object' ? source.switches : {};
  const patch = {
    enabled: source.enabled === true,
    comment_live: source.commentLive === true,
    comment_grace_secs: clampCommentGrace(source.commentGrace),
    episodic: switches.episodic !== false,
    members: switches.members !== false,
    auto: switches.auto === true,
    direct: switches.direct !== false,
    knowledge: switches.knowledge !== false,
    stickers: switches.stickers !== false,
    model: String(source.model ?? ''),
    pins: Array.isArray(source.pins) ? source.pins.map(pin => String(pin).trim()).filter(Boolean) : [],
    aliases: Array.isArray(source.aliases) ? source.aliases.map(name => String(name).trim()).filter(Boolean) : [],
  };
  if (source.groupModes !== undefined) patch.group_modes = { ...source.groupModes };
  if (source.learning !== undefined) patch.learning = source.learning;
  if (source.modelProvider !== undefined) patch.model_provider = String(source.modelProvider);
  if (source.visionProvider !== undefined) patch.vision_provider = String(source.visionProvider);
  if (source.visionModel !== undefined) patch.vision_model = String(source.visionModel);
  if (source.replyRoutes !== undefined) patch.reply_routes = normalizeModelRoutes(source.replyRoutes, true);
  if (source.plannerRoutes !== undefined) patch.planner_routes = normalizeModelRoutes(source.plannerRoutes);
  if (source.imageGeneration !== undefined) patch.image_generation = imageGenerationPatch(source.imageGeneration);
  if (source.collectImages !== undefined) patch.collect_images = source.collectImages === true;
  if (source.imageExtraHourly !== undefined) patch.image_extra_hourly = Number(source.imageExtraHourly);
  // wake 只在调用方显式带上时进 patch：老调用方与老测试的 payload 保持不变。
  if (source.wake && typeof source.wake === 'object') patch.wake = normalizeWake(source.wake);
  if (source.talk !== undefined) patch.talk = typeof source.talk === 'number' ? source.talk : formInteger(source.talk);
  if (source.replyTasksPerHour !== undefined) patch.reply_tasks_per_hour = source.replyTasksPerHour === null ? null : formInteger(source.replyTasksPerHour);
  if (source.postBotJudgeSecs !== undefined) patch.post_bot_judge_secs = formInteger(source.postBotJudgeSecs);
  // memory knobs 同理：只有显式带上才写入，避免旧保存路径抹掉后端默认。
  if (source.memory && typeof source.memory === 'object') {
    patch.memory = memoryKnobsPatch(source.memory, source.memoryFallback || null);
  }
  // tools 同理：只有显式带上才写入，避免旧保存路径抹掉后端默认；省略字段靠 deep-merge 保 search。
  if (source.tools && typeof source.tools === 'object') {
    patch.tools = toolsPatch(source.tools, source.toolsFallback || null);
  }
  // prefer packs 同理：只有显式带上才写入，避免旧保存路径清空优选列表。
  if (source.knowledgePreferPacks !== undefined) {
    patch.knowledge_prefer_packs = knowledgePreferPacksPatch(
      source.knowledgePreferPacks,
      source.knowledgePreferPacksFallback || null,
    );
  }
  // caption prefer 独立：不得与 knowledgePreferPacks 共用一个控件。
  if (source.captionPreferPacks !== undefined) {
    patch.caption_prefer_packs = captionPreferPacksPatch(
      source.captionPreferPacks,
      source.captionPreferPacksFallback || null,
    );
  }
  // prefer docs 独立：不得与 prefer packs 或 knowledge+caption docs 共用一个控件。
  if (source.knowledgePreferDocs !== undefined) {
    patch.knowledge_prefer_docs = knowledgePreferDocsPatch(
      source.knowledgePreferDocs,
      source.knowledgePreferDocsFallback || null,
    );
  }
  if (source.captionPreferDocs !== undefined) {
    patch.caption_prefer_docs = captionPreferDocsPatch(
      source.captionPreferDocs,
      source.captionPreferDocsFallback || null,
    );
  }
  if (source.knowledgeSources !== undefined) patch.knowledge_sources = normalizeSourceMap(source.knowledgeSources);
  return patch;
}

export function llmPatchMatches(patch, savedLlm) {
  if (!savedLlm || typeof savedLlm !== 'object') return false;
  if (Boolean(savedLlm.enabled) !== patch.enabled) return false;
  if (patch.group_modes !== undefined && JSON.stringify(patch.group_modes) !== JSON.stringify(savedLlm.group_modes || {})) return false;
  if (patch.learning !== undefined && JSON.stringify(normalizeLearning(patch.learning)) !== JSON.stringify(normalizeLearning(savedLlm.learning))) return false;
  if ((savedLlm.comment_live === true) !== patch.comment_live) return false;
  if (clampCommentGrace(savedLlm.comment_grace_secs) !== patch.comment_grace_secs) return false;
  if ((savedLlm.episodic !== false) !== patch.episodic) return false;
  if ((savedLlm.members !== false) !== patch.members) return false;
  if ((savedLlm.auto === true) !== patch.auto) return false;
  if ((savedLlm.direct !== false) !== patch.direct) return false;
  if ((savedLlm.knowledge !== false) !== patch.knowledge) return false;
  if ((savedLlm.stickers !== false) !== patch.stickers) return false;
  if (String(savedLlm.model ?? '') !== patch.model) return false;
  for (const key of ['model_provider', 'vision_provider', 'vision_model']) {
    if (patch[key] !== undefined && String(savedLlm[key] ?? '') !== patch[key]) return false;
  }
  for (const key of ['reply_routes', 'planner_routes']) {
    if (patch[key] === undefined) continue;
    if (!Array.isArray(patch[key]) || !Array.isArray(savedLlm[key]) || patch[key].length !== savedLlm[key].length) return false;
    if (patch[key].some((route, index) => route.provider_id !== savedLlm[key][index]?.provider_id
      || route.model_id !== savedLlm[key][index]?.model_id)) return false;
  }
  if (patch.image_generation !== undefined && !imageGenerationMatches(patch.image_generation, savedLlm.image_generation)) return false;
  if (patch.collect_images !== undefined && (savedLlm.collect_images === true) !== patch.collect_images) return false;
  if (patch.image_extra_hourly !== undefined && (savedLlm.image_extra_hourly ?? 6) !== patch.image_extra_hourly) return false;
  const pins = Array.isArray(savedLlm.pins) ? savedLlm.pins.map(String) : [];
  if (JSON.stringify(pins) !== JSON.stringify(patch.pins)) return false;
  const aliases = Array.isArray(savedLlm.aliases) ? savedLlm.aliases.map(String) : [];
  if (JSON.stringify(aliases) !== JSON.stringify(patch.aliases)) return false;
  if (!(patch.wake === undefined || wakeMatches(patch.wake, savedLlm.wake))) return false;
  if (patch.talk !== undefined && normalizeTalk(savedLlm.talk) !== patch.talk) return false;
  if (patch.reply_tasks_per_hour !== undefined && normalizeReplyTasksLimit(savedLlm.reply_tasks_per_hour) !== patch.reply_tasks_per_hour) return false;
  if (patch.post_bot_judge_secs !== undefined && clampPostBotJudgeSecs(savedLlm.post_bot_judge_secs) !== patch.post_bot_judge_secs) return false;
  if (patch.memory !== undefined && !memoryKnobsMatches(patch.memory, savedLlm.memory)) return false;
  if (patch.tools !== undefined && !toolsMatches(patch.tools, savedLlm.tools)) return false;
  if (patch.knowledge_sources !== undefined && !sourceMapsMatch(patch.knowledge_sources, savedLlm.knowledge_sources)) return false;
  if (
    patch.knowledge_prefer_packs !== undefined
    && !knowledgePreferPacksMatches(patch.knowledge_prefer_packs, savedLlm.knowledge_prefer_packs)
  ) {
    return false;
  }
  if (
    patch.caption_prefer_packs !== undefined
    && !captionPreferPacksMatches(patch.caption_prefer_packs, savedLlm.caption_prefer_packs)
  ) {
    return false;
  }
  if (
    patch.knowledge_prefer_docs !== undefined
    && !knowledgePreferDocsMatches(patch.knowledge_prefer_docs, savedLlm.knowledge_prefer_docs)
  ) {
    return false;
  }
  if (
    patch.caption_prefer_docs !== undefined
    && !captionPreferDocsMatches(patch.caption_prefer_docs, savedLlm.caption_prefer_docs)
  ) {
    return false;
  }
  return true;
}

// ---------- 纯函数：什么时候能插话（wake） ----------

// 默认值与 src/notify/config.rs 里的 Wake::default() 保持一致。
export function normalizeWake(raw) {
  const source = raw && typeof raw === 'object' ? raw : {};
  const keywords = Array.isArray(source.keywords)
    ? source.keywords.map(word => String(word ?? '').trim()).filter(Boolean)
    : [...WAKE_DEFAULT_KEYWORDS];
  return {
    name: source.name !== false,
    topic: source.topic === true,
    permille: clampWakePermille(source.permille ?? WAKE_DEFAULT.permille, WAKE_DEFAULT.permille),
    keywords,
  };
}

export function wakeFromView(root) {
  const wake = root?.config?.llm?.wake;
  return normalizeWake(wake);
}

// 数字输入框清空时 Number('') 是 0，不能当成用户想调到 0；先回落到原值再夹取。
export function clampWakePermille(value, fallback = 0) {
  const raw = typeof value === 'string' && value.trim() === '' ? NaN : Number(value);
  if (!Number.isFinite(raw)) return Math.min(WAKE_MAX_PERMILLE, Math.max(0, Math.round(fallback)));
  return Math.min(WAKE_MAX_PERMILLE, Math.max(0, Math.round(raw)));
}

export function parseWakeKeywords(text) {
  return String(text ?? '')
    .split(/\r?\n/)
    .map(line => line.trim())
    .filter(Boolean);
}

export function wakeKeywordsText(keywords) {
  return (Array.isArray(keywords) ? keywords : []).map(word => String(word ?? '')).join('\n');
}

// 表单 → config.llm.wake。form 里缺的字段沿用已保存值，这样老 DOM（或老测试）
// 只改别的设置时不会把 wake 顺手覆盖成默认值。
export function wakePatch(form = {}, saved = undefined) {
  const base = normalizeWake(saved);
  const source = form && typeof form === 'object' ? form : {};
  const words = source.keywords === undefined
    ? base.keywords
    : (Array.isArray(source.keywords) ? source.keywords : parseWakeKeywords(source.keywords));
  return {
    name: typeof source.name === 'boolean' ? source.name : base.name,
    topic: typeof source.topic === 'boolean' ? source.topic : base.topic,
    permille: source.permille === undefined
      ? base.permille
      : clampWakePermille(source.permille, base.permille),
    keywords: words.map(word => String(word ?? '').trim()).filter(Boolean),
  };
}

// 本地预校验，文案尽量贴后端；合法时返回空串。
export function validateWake(wake) {
  const source = wake && typeof wake === 'object' ? wake : {};
  const keywords = Array.isArray(source.keywords) ? source.keywords : [];
  if (keywords.length > WAKE_MAX_KEYWORDS) {
    return `话题词最多 ${WAKE_MAX_KEYWORDS} 个，当前 ${keywords.length} 个。`;
  }
  if (keywords.some(word => String(word ?? '').trim() === '')) {
    return '话题词不能是空行。';
  }
  const tooLong = keywords.find(word => [...String(word).trim()].length > WAKE_KEYWORD_MAX_CHARS);
  if (tooLong !== undefined) {
    return `「${String(tooLong).trim()}」太长了，话题词最多 ${WAKE_KEYWORD_MAX_CHARS} 个字。`;
  }
  return '';
}

export function wakeMatches(left, right) {
  const a = normalizeWake(left);
  const b = normalizeWake(right);
  return a.name === b.name
    && a.topic === b.topic
    && a.permille === b.permille
    && JSON.stringify(a.keywords) === JSON.stringify(b.keywords);
}


export function parsePins(text) {
  return String(text ?? '')
    .split(/\r?\n/)
    .map(line => line.trim())
    .filter(Boolean);
}

export function pinStats(pins) {
  const list = Array.isArray(pins) ? pins : [];
  const join = list.join('');
  const bytes = typeof TextEncoder === 'function'
    ? new TextEncoder().encode(join).length
    : Buffer.byteLength(join, 'utf8');
  return { count: list.length, bytes };
}

export function parseAliases(text) {
  return String(text ?? '')
    .split(/\r?\n/)
    .map(line => line.trim())
    .filter(Boolean);
}

export function aliasesProblem(aliases) {
  const list = Array.isArray(aliases) ? aliases : [];
  if (list.length > LLM_MAX_ALIASES) {
    return `名字最多 ${LLM_MAX_ALIASES} 个，当前 ${list.length} 个。`;
  }
  const tooLong = list.find(name => [...String(name)].length > LLM_ALIAS_MAX_CHARS);
  if (tooLong) return `「${tooLong}」太长了，名字最多 ${LLM_ALIAS_MAX_CHARS} 个字。`;
  return '';
}

export function pinsProblem(pins) {
  const { count, bytes } = pinStats(pins);
  if (count > LLM_MAX_PINS) return `置顶最多 ${LLM_MAX_PINS} 条，当前 ${count} 条。`;
  if (bytes > LLM_MAX_PIN_BYTES) return `置顶合计最多 ${LLM_MAX_PIN_BYTES} 字节，当前 ${bytes} 字节。`;
  return '';
}

function charLength(value) {
  return [...String(value ?? '')].length;
}

// 配置补丁现在只管开关/接话模型/置顶；提供商走独立保存路径。
export function llmPatchIssues(patch) {
  const problems = [];
  const add = (field, message) => problems.push({ field, message });
  if (patch?.talk !== undefined && (!Number.isInteger(patch.talk) || patch.talk < 0 || patch.talk > 100)) add('talk', '插话意愿请填写 0–100 的整数。');
  if (patch?.reply_tasks_per_hour !== undefined && patch.reply_tasks_per_hour !== null && (!Number.isInteger(patch.reply_tasks_per_hour) || patch.reply_tasks_per_hour < 1 || patch.reply_tasks_per_hour > 600)) add('reply_tasks_per_hour', '回话任务启动上限请填写每群每小时 1–600 次，或关闭限制。');
  if (patch?.post_bot_judge_secs !== undefined && (!Number.isInteger(patch.post_bot_judge_secs) || patch.post_bot_judge_secs < 60 || patch.post_bot_judge_secs > 300)) add('post_bot_judge_secs', '留意后续请填写 60–300 秒的整数。');
  if (Boolean(patch?.vision_provider) !== Boolean(patch?.vision_model)) add('vision_model', 'Image View 模型需要同时选择提供商和型号。');
  if (patch?.image_generation !== undefined) problems.push(...imageGenerationIssues(patch.image_generation));
  for (const key of ['reply_routes', 'planner_routes']) {
    if (patch?.[key] !== undefined) {
      const problem = modelRoutesProblem(patch[key]);
      if (problem) add(key, problem);
    }
  }
  if (patch?.image_extra_hourly !== undefined && (!Number.isInteger(patch.image_extra_hourly) || patch.image_extra_hourly < 1 || patch.image_extra_hourly > 30)) add('image_extra_hourly', '额外 Image View 调用上限需为每小时 1–30 次。');
  const pinIssue = pinsProblem(patch?.pins);
  if (pinIssue) add('pins', pinIssue);
  const aliasIssue = aliasesProblem(patch?.aliases);
  if (aliasIssue) add('aliases', aliasIssue);
  const wakeIssue = validateWake(patch?.wake);
  if (wakeIssue) add('wake.keywords', wakeIssue);
  return problems;
}

export const validateLlmPatch = patch => llmPatchIssues(patch).map(issue => issue.message);

export function llmIssueTarget(field) {
  const targets = {
    talk: IDS.talkValue, reply_tasks_per_hour: IDS.replyLimit, post_bot_judge_secs: IDS.postBotSeconds,
    vision_model: IDS.visionChoose, vision_provider: IDS.visionChoose, image_extra_hourly: 'notify-sticker-collect-budget',
    reply_routes: IDS.modelChoose, planner_routes: IDS.plannerChoose,
    image_generation: IDS.imageProvider, 'image_generation.enabled': IDS.imageEnabled,
    'image_generation.provider_id': IDS.imageProvider, 'image_generation.model_id': IDS.imageModel,
    'image_generation.per_group_hourly': IDS.imageHourly,
    pins: IDS.pins, aliases: IDS.aliases, wake: IDS.wakeKeywords, 'wake.keywords': IDS.wakeKeywords,
    'learning.public_topics': 'notify-llm-learning-topics', 'learning.batches_per_scope_hour': 'notify-llm-learning-batches',
    'learning.model_attempts_per_hour': 'notify-llm-learning-models', 'learning.searches_per_hour': 'notify-llm-learning-searches',
  };
  return targets[String(field || '').replace(/^(?:config\.)?llm\./, '')] || null;
}

export function baseUrlProblem(value) {
  const raw = String(value ?? '').trim();
  if (!raw) return '';
  let url;
  try {
    url = new URL(raw);
  } catch {
    return '不是合法的 URL。';
  }
  if (url.username || url.password) return '不能包含用户名或密码。';
  if (url.search || url.hash) return '不能带查询参数或片段。';
  if (url.protocol === 'https:') return '';
  const loopback = url.hostname === '127.0.0.1' || url.hostname === 'localhost' || url.hostname === '[::1]' || url.hostname === '::1';
  if (url.protocol === 'http:' && loopback) return '';
  return '必须使用 https://（仅本机可用 http://127.0.0.1 / localhost / [::1]）。';
}

// 保存前本地预校验；后端仍会完整校验，错误以 data.message 为准。
export function validateProviders(providers) {
  const list = Array.isArray(providers) ? providers : [];
  const problems = [];
  if (list.length > LLM_MAX_PROVIDERS) problems.push(`最多 ${LLM_MAX_PROVIDERS} 个提供商。`);
  const seen = new Set();
  list.forEach((provider, index) => {
    const raw = provider && typeof provider === 'object' ? provider : {};
    const p = normalizeProvider(raw);
    const slot = `提供商 ${index + 1}`;
    if (p.id) {
      if (seen.has(p.id)) problems.push(`${slot}：id 重复。`);
      seen.add(p.id);
    }
    if (!p.name.trim()) problems.push(`${slot}：名称不能为空。`);
    else if (charLength(p.name) > 40) problems.push(`${slot}：名称最多 40 个字符。`);
    const urlIssue = baseUrlProblem(p.base_url);
    if (urlIssue) problems.push(`${slot}：${urlIssue}`);
    if (!p.id && !p.base_url.trim()) problems.push(`${slot}：新提供商需要 API 地址。`);
    const rawModels = Array.isArray(raw.models) ? raw.models : [];
    if (rawModels.length > LLM_MAX_MODELS) problems.push(`${slot}：最多 ${LLM_MAX_MODELS} 个模型。`);
    rawModels.forEach((rawModel, modelIndex) => {
      const rawEfforts = rawModel && Array.isArray(rawModel.efforts) ? rawModel.efforts : [];
      if (rawEfforts.length > LLM_MAX_EFFORTS) problems.push(`${slot} 模型 ${modelIndex + 1}：最多 ${LLM_MAX_EFFORTS} 个档位。`);
    });
    p.models.forEach((model, modelIndex) => {
      const modelSlot = `${slot} 模型 ${modelIndex + 1}`;
      if (model.token_input) {
        for (const [key, label] of [['context_window', '上下文窗口'], ['max_tokens', '输出上限']]) {
          const parsed = parseModelTokens(model.token_input[key], key === 'context_window');
          if (parsed.error) problems.push(`${modelSlot} ${label}：${parsed.error}`);
        }
      }
      if (!model.id.trim()) problems.push(`${modelSlot}：模型 ID 不能为空。`);
      else if (charLength(model.id) > 120) problems.push(`${modelSlot}：模型 ID 最多 120 个字符。`);
      if (charLength(model.name) > 120) problems.push(`${modelSlot}：显示名最多 120 个字符。`);
      if (model.max_tokens < 1 || model.max_tokens > 1000000) problems.push(`${modelSlot}：输出上限需在 1–1000000 之间。`);
      if (model.context_window !== 0 && (model.context_window < 1024 || model.context_window > 2000000)) {
        problems.push(`${modelSlot}：上下文窗口需为 0（未知）或 1024–2000000。`);
      }
      if (model.efforts.length > LLM_MAX_EFFORTS) problems.push(`${modelSlot}：最多 ${LLM_MAX_EFFORTS} 个档位。`);
      model.efforts.forEach((item, effortIndex) => {
        if (!item.id.trim()) problems.push(`${modelSlot} 档位 ${effortIndex + 1}：档位名不能为空。`);
        else if (charLength(item.id) > 32) problems.push(`${modelSlot} 档位 ${effortIndex + 1}：档位名最多 32 个字符。`);
        if (item.kind.kind === 'level' && !item.kind.value.trim()) {
          problems.push(`${modelSlot} 档位 ${effortIndex + 1}：请填 API 参数值。`);
        }
        if (item.kind.kind === 'budget' && (!Number.isInteger(item.kind.value) || item.kind.value <= 0)) {
          problems.push(`${modelSlot} 档位 ${effortIndex + 1}：预算 token 必须是正整数。`);
        }
      });
    });
  });
  return problems;
}

export function assistantUpdate(localId, assistant) {
  return [{ local_id: localId, assistant: assistant === true }];
}

// 情景记忆按群隔离：先按 local_id 分组，组内 at 倒序；组间按最近一条倒序。
export function memoryGroups(memory) {
  const groups = new Map();
  for (const item of normalizeMemory(memory)) {
    if (!groups.has(item.local_id)) groups.set(item.local_id, []);
    groups.get(item.local_id).push(item);
  }
  return [...groups.entries()]
    .map(([localId, items]) => {
      items.sort((a, b) => b.at - a.at);
      return {
        local_id: localId,
        label: items[0].group || `群 ${localId}`,
        items,
      };
    })
    .sort((a, b) => (b.items[0]?.at ?? 0) - (a.items[0]?.at ?? 0) || a.local_id - b.local_id);
}

export function memoryDeletePath(localId, id) {
  const path = localId === null || localId === undefined
    ? '/api/notify/llm/memory'
    : `/api/notify/llm/memory?local_id=${encodeURIComponent(localId)}`;
  return id ? `${path}&id=${encodeURIComponent(id)}` : path;
}

export function memoryClearPath(localId) {
  return `${memoryDeletePath(localId)}${localId == null ? '?' : '&'}all=true`;
}

export function memoryDeletePrecondition(path, row) {
  if(!row || row.memory_revision==null || row.memory_generation==null)return path;
  const selection=row.selection?`&selection=${encodeURIComponent(JSON.stringify(row.selection))}`:'';
  const receipt=row.knowledge_receipt?`&expected_knowledge_receipt=${encodeURIComponent(row.knowledge_receipt)}`:'';
  return `${path}&expected_revision=${encodeURIComponent(row.memory_revision)}&expected_generation=${encodeURIComponent(row.memory_generation)}${receipt}${selection}`;
}

/** Both stored kinds share the list, filters and sorting. */
export function memoryRows(episodes, members, filters = {}) {
  const rows = [
    ...normalizeMemory(episodes).map(item => ({ ...item, kind: 'episode', title: item.topic || '群里的事' })),
    ...normalizeMemberProfiles(members).map(item => ({
      ...item, id: item.key, kind: 'member', title: item.display_name, text: item.facts,
    })),
  ];
  const query = String(filters.query ?? '').trim().toLowerCase();
  const group = filters.group == null ? '' : String(filters.group);
  const kind = String(filters.kind ?? 'all');
  return rows.filter(row => (!group || String(row.local_id) === group)
    && (kind === 'all' || kind === 'content' && (row.kind === 'episode' || row.text.trim())
      || kind === 'names' && row.kind === 'member' && !row.text.trim()
      || kind === 'member' && row.kind === 'member' && row.text.trim()
      || kind === 'episode' && row.kind === 'episode')
    && (!query || `${row.group} ${row.title} ${row.text} ${JSON.stringify(row.names || {})}`.toLowerCase().includes(query)))
    .sort((a, b) => b.at - a.at || a.local_id - b.local_id || a.id.localeCompare(b.id));
}

export function memoryRowKey(row) {
  return JSON.stringify([row.kind, row.local_id, row.id, row.origin,
    row.selection?.legacy, row.selection?.legacy_origin, row.selection?.audience]);
}

export function memoryPage(episodes, members, filters = {}, page = 0) {
  const all = memoryRows(episodes, members, { group: filters.group });
  const matched = memoryRows(episodes, members, filters);
  const pages = Math.max(1, Math.ceil(matched.length / 25));
  const currentPage = Math.max(0, Math.min(pages - 1, Number.isInteger(page) ? page : 0));
  return { all, matched, page: currentPage, pages, rows: matched.slice(currentPage * 25, currentPage * 25 + 25),
    identities: all.filter(row => row.kind === 'member' && row.name_editable !== false).length,
    notes: all.filter(row => row.kind === 'member' && row.text.trim()).length,
    episodes: all.filter(row => row.kind === 'episode').length };
}

// 成员档案：GET 的 llm.members 数组。key 是不透明句柄，只用于删除，不在界面上解释。
export function normalizeMemberProfiles(members) {
  if (!Array.isArray(members)) return [];
  return members.flatMap(item => {
    const raw = item && typeof item === 'object' ? item : {};
    const localId = intOr(raw.local_id, null);
    const key = String(raw.key ?? '');
    if (localId === null || !key) return [];
    return [{
      local_id: localId,
      group: String(raw.group ?? ''),
      key,
      label: String(raw.label ?? ''),
      display_name: String(raw.display_name || raw.label || `成员 ${key.slice(0, 6)}`),
      names: raw.names || {},
      origin: raw.origin || null,
      name_editable: raw.name_editable !== false,
      learned_ids: Array.isArray(raw.learned_ids) ? raw.learned_ids : [],
      selection: raw.selection || null,
      memory_revision: raw.memory_revision == null ? null : intOr(raw.memory_revision, null),
      memory_generation: raw.memory_generation == null ? null : intOr(raw.memory_generation, null),
      knowledge_receipt: typeof raw.knowledge_receipt === 'string' ? raw.knowledge_receipt : null,
      facts: String(raw.facts ?? ''),
      at: intOr(raw.at, 0),
    }];
  });
}

// 成员档案同样按群隔离：先按 local_id 分组，组内 at 倒序；组间按最近一条倒序。
export function memberGroups(members) {
  const groups = new Map();
  for (const item of normalizeMemberProfiles(members)) {
    if (!groups.has(item.local_id)) groups.set(item.local_id, []);
    groups.get(item.local_id).push(item);
  }
  return [...groups.entries()]
    .map(([localId, items]) => {
      items.sort((a, b) => b.at - a.at);
      return {
        local_id: localId,
        label: items[0].group || `群 ${localId}`,
        items,
      };
    })
    .sort((a, b) => (b.items[0]?.at ?? 0) - (a.items[0]?.at ?? 0) || a.local_id - b.local_id);
}

export function memberDeletePath(localId, key) {
  return `/api/notify/llm/members?local_id=${encodeURIComponent(localId)}&key=${encodeURIComponent(key)}`;
}

// ---------- 表情包：纯函数 ----------

// GET 的 llm.stickers 形如 { items: [{ name, file, bytes, at, tags }] }。
// file 是不透明句柄，只用于拼预览 / 删除 URL；空名字或空句柄直接丢掉。
// 标签是额外的检索词，模型也能用 [[sticker:标签]] 要图。
export const STICKER_MAX_TAGS = 4;
export const STICKER_MAX_TAG_CHARS = 8;

// 输入框 / 接口里的标签：中英文逗号、顿号、空白都算分隔符；去空、去重、保序。
export function parseStickerTags(raw) {
  const parts = Array.isArray(raw) ? raw : String(raw ?? '').split(/[,，、\s]+/);
  const out = [];
  for (const part of parts) {
    const tag = String(part ?? '').trim();
    if (!tag || out.includes(tag)) continue;
    out.push(tag);
  }
  return out;
}

// 空串表示合法；否则返回可直接展示的中文提示（服务端仍会再校验一遍）。
export function stickerTagsProblem(tags) {
  const list = Array.isArray(tags) ? tags : parseStickerTags(tags);
  if (list.length > STICKER_MAX_TAGS) return `标签最多 ${STICKER_MAX_TAGS} 个。`;
  if (list.some(tag => Array.from(String(tag)).length > STICKER_MAX_TAG_CHARS)) {
    return `每个标签最多 ${STICKER_MAX_TAG_CHARS} 个字。`;
  }
  if (list.some(tag => /[\u0000-\u001f\u007f]/.test(String(tag)))) {
    return '标签里不能有控制字符。';
  }
  return '';
}

export function normalizeStickers(stickers) {
  const items = Array.isArray(stickers)
    ? stickers
    : (Array.isArray(stickers?.items) ? stickers.items : []);
  return items.flatMap(item => {
    const raw = item && typeof item === 'object' ? item : {};
    const name = String(raw.name ?? '').trim();
    const file = String(raw.file ?? '').trim();
    if (!name || !file) return [];
    return [{
      name,
      file,
      bytes: intOr(raw.bytes, 0),
      at: intOr(raw.at, 0),
      tags: parseStickerTags(raw.tags).slice(0, STICKER_MAX_TAGS),
    }];
  });
}

// 同名多张合成一组；组间按名字第一次出现的顺序，重拉面板后位置不跳。
export function stickerGroups(items) {
  const groups = new Map();
  for (const item of normalizeStickers(items)) {
    if (!groups.has(item.name)) groups.set(item.name, []);
    groups.get(item.name).push(item);
  }
  return [...groups.entries()].map(([name, list]) => ({ name, items: list }));
}

export function stickerUploadPath(name, tags = []) {
  const base = `/api/notify/llm/stickers?name=${encodeURIComponent(String(name ?? '').trim())}`;
  const list = parseStickerTags(tags);
  return list.length ? `${base}&tags=${encodeURIComponent(list.join(','))}` : base;
}

// 手改标签走 PUT，资源是固定子路径，不会和 {file} 预览路径撞车。
export function stickerTagsPath() {
  return '/api/notify/llm/stickers/tags';
}

export function stickerPreviewPath(file) {
  return `/api/notify/llm/stickers/${encodeURIComponent(String(file ?? ''))}`;
}

// 预览与删除是同一个资源路径，只是方法不同。
export function stickerDeletePath(file) {
  return stickerPreviewPath(file);
}

const STICKER_ERROR_MESSAGES = {
  unsupported_type: '只收 jpeg/png/gif/webp 图片。',
  too_large: '单张不能超过 8 MiB。',
  gallery_full: '图库最多 2000 张，先删掉几张再传。',
  gallery_total: '图库总量不能超过 512 MiB，先删掉几张再传。',
  invalid_name: '名字要 1–12 个字，且不能带控制字符。',
  invalid_tag: `标签最多 ${STICKER_MAX_TAGS} 个，每个最多 ${STICKER_MAX_TAG_CHARS} 个字，且不能带控制字符。`,
};

export function stickerErrorMessage(error) {
  const body = error?.body && typeof error.body === 'object' ? error.body : {};
  const data = body.data && typeof body.data === 'object' ? body.data : {};
  const code = data.code || body.code || error?.code;
  if (code && STICKER_ERROR_MESSAGES[code]) return STICKER_ERROR_MESSAGES[code];
  const message = body.message || data.message || error?.message;
  return message ? String(message) : '上传失败，请稍后重试。';
}

// 选文件后用文件名兜底：去掉最后一个扩展名、去掉控制字符、按字符截 12 个。
export function stickerNameFromFile(fileName) {
  const raw = String(fileName ?? '').trim();
  const dot = raw.lastIndexOf('.');
  const stem = dot > 0 ? raw.slice(0, dot) : raw;
  const clean = stem.replace(/[\u0000-\u001f\u007f]/g, '').trim();
  return Array.from(clean).slice(0, 12).join('');
}

// ---------- 人格卡：纯函数 ----------

// 内置卡不住在 `cards` 里，它有自己的 id 和字段；`cards` 永远不含它。
export const PERSONA_BUILTIN_ID = 'builtin';

export function normalizePersonaCard(card = {}) {
  const raw = card && typeof card === 'object' ? card : {};
  return {
    id: String(raw.id ?? ''),
    name: String(raw.name ?? ''),
    content: String(raw.content ?? ''),
    updated_at: intOr(raw.updated_at, 0),
  };
}

export function normalizePersonas(personas) {
  const raw = personas && typeof personas === 'object' ? personas : {};
  const cards = Array.isArray(raw.cards) ? raw.cards.slice(0, LLM_MAX_PERSONAS).map(normalizePersonaCard) : [];
  const ids = new Set(cards.map(card => card.id).filter(Boolean));
  const defaultId = typeof raw.default_id === 'string' ? raw.default_id : '';
  const builtin = raw.builtin && typeof raw.builtin === 'object' ? raw.builtin : {};
  return {
    revision: intOr(raw.revision, 0),
    ...(sharedEdit(raw) ? { sharedEdit: sharedEdit(raw) } : {}),
    // "" 和 "builtin" 都指向内置卡；空串原样留着，用户没动过下拉就不改它。
    default_id: defaultId === PERSONA_BUILTIN_ID || ids.has(defaultId) ? defaultId : '',
    cards,
    builtin: {
      id: PERSONA_BUILTIN_ID,
      name: String(builtin.name ?? '').trim() || PERSONA_BUILTIN_FALLBACK.name,
      content: String(builtin.content ?? ''),
      overridden: builtin.overridden === true,
      updated_at: intOr(builtin.updated_at, 0),
    },
  };
}

// "" 与 "builtin" 在界面上是一件事（用内置卡），但提交时要保真：
// 没动过下拉就回传服务端的原值，动过才发选中的那个。
export function personaDefaultSemantic(value) {
  return String(value ?? '') === '' ? PERSONA_BUILTIN_ID : String(value);
}

export function personaDefaultSelected(personas, draft) {
  return personaDefaultSemantic(draft == null ? personas?.default_id : draft);
}

export function personaDefaultSubmit(personas, draft) {
  if (draft !== null && draft !== undefined) return String(draft);
  return String(personas?.default_id ?? '');
}

// 列表行也做成纯数据：内置卡永远第一张，副标题和可用按钮由这里定。
export function personaRows(personas) {
  const current = normalizePersonas(personas);
  const builtinIsDefault = personaDefaultSemantic(current.default_id) === PERSONA_BUILTIN_ID;
  const rows = [{
    kind: 'builtin',
    id: PERSONA_BUILTIN_ID,
    name: current.builtin.name,
    subtitle: current.builtin.overridden ? '已覆盖' : '出厂',
    isDefault: builtinIsDefault,
    // 没覆盖过就没有可恢复的东西，不画「恢复默认」。
    actions: current.builtin.overridden ? ['edit', 'saveAs', 'restore'] : ['edit', 'saveAs'],
  }];
  for (const card of current.cards) {
    rows.push({
      kind: 'card',
      id: card.id,
      name: card.name,
      updatedAt: card.updated_at,
      isDefault: card.id === current.default_id,
      actions: ['edit', 'default', 'delete'],
    });
  }
  return rows;
}

// 编辑器有三种来路：自己的卡、改内置卡、把内置卡另存为新卡。
export function personaEditorHeading(editor, personas) {
  if (!editor?.open) return '新建人格卡';
  if (editor.mode === 'builtin') return '编辑内置卡';
  if (editor.mode === 'copy') return `另存为：${personas?.builtin?.name || PERSONA_BUILTIN_FALLBACK.name}`;
  const card = (personas?.cards || []).find(item => item.id === editor.id);
  return card ? `正在编辑：${card.name || '未命名'}` : '新建人格卡';
}

export function personaSaveLabel(editor) {
  if (!editor?.open) return '保存这张';
  if (editor.mode === 'builtin') return '保存覆盖';
  if (editor.mode === 'copy') return '另存为';
  return '保存这张';
}

export function personaEditorDirty(editor, personas, name, content) {
  if (!editor?.open) return false;
  if (editor.mode === 'builtin' || editor.mode === 'copy') {
    const builtin = personas?.builtin || PERSONA_BUILTIN_FALLBACK;
    return name !== builtin.name || content !== builtin.content;
  }
  if (editor.id) {
    const card = (personas?.cards || []).find(item => item.id === editor.id);
    if (!card) return true;
    return name !== card.name || content !== card.content;
  }
  return name.trim() !== '' || content !== '';
}

/// 有未保存的改动吗：下拉选择算草稿，编辑器里的输入也算。
export function personaDraftDirty(personas, editor, draftDefault, name, content) {
  if (draftDefault !== null && draftDefault !== undefined
    && personaDefaultSemantic(draftDefault) !== personaDefaultSemantic(personas?.default_id)) {
    return true;
  }
  return personaEditorDirty(editor, personas, name, content);
}

// 整表替换：已有卡原样回传 id，新卡 id 传空串让服务端分配。
// `builtin` / `clear_builtin` 都可选：都不带 = 保留服务端当前的覆盖。
export function personaSaveBody(personas, cards, defaultId, options = {}) {
  const body = {
    expected_revision: intOr(personas?.revision, 0),
    default_id: String(defaultId ?? ''),
    cards: (Array.isArray(cards) ? cards : []).map(card => ({
      id: String(card?.id ?? ''),
      name: String(card?.name ?? '').trim(),
      content: String(card?.content ?? ''),
    })),
  };
  if (options.builtin && typeof options.builtin === 'object') {
    body.builtin = {
      name: String(options.builtin.name ?? '').trim(),
      content: String(options.builtin.content ?? ''),
    };
  } else if (options.clearBuiltin === true) {
    body.clear_builtin = true;
  }
  return body;
}

// 卡名与正文的通用校验：自己的卡和内置卡用同一套上限。
function personaTextProblems(name, content, slot) {
  const problems = [];
  const trimmed = String(name ?? '').trim();
  if (!trimmed) problems.push(`${slot}：卡名不能为空。`);
  else if (charLength(trimmed) > LLM_PERSONA_NAME_MAX) problems.push(`${slot}：卡名最多 ${LLM_PERSONA_NAME_MAX} 个字符。`);
  if (charLength(content ?? '') > LLM_PERSONA_CONTENT_MAX) {
    problems.push(`${slot}：人格说明最多 ${LLM_PERSONA_CONTENT_MAX} 个字符。`);
  }
  return problems;
}

export function validatePersonaCards(cards, defaultId = '') {
  const list = Array.isArray(cards) ? cards : [];
  const problems = [];
  if (list.length > LLM_MAX_PERSONAS) problems.push(`人格卡最多 ${LLM_MAX_PERSONAS} 张。`);
  list.forEach((card, index) => {
    problems.push(...personaTextProblems(card?.name, card?.content, `第 ${index + 1} 张`));
  });
  const target = String(defaultId ?? '');
  if (target && target !== PERSONA_BUILTIN_ID && !list.some(card => card.id === target)) {
    problems.push('默认卡不在列表里。');
  }
  return problems;
}

export function validatePersonaBuiltin(builtin) {
  return personaTextProblems(builtin?.name, builtin?.content, '内置卡');
}

// 删除没有单独路由：从整表里去掉这张；删掉默认卡时把 default_id 交给服务端清空。
export function personaTableAfterDelete(personas, id, selectedDefault) {
  const cards = Array.isArray(personas?.cards) ? personas.cards : [];
  const defaultId = selectedDefault === undefined
    ? String(personas?.default_id ?? '')
    : String(selectedDefault ?? '');
  return {
    default_id: defaultId === id ? '' : defaultId,
    cards: cards.filter(card => card.id !== id).map(card => ({ ...card })),
  };
}

export function personaCopyDraft(personas) {
  const builtin = personas?.builtin || PERSONA_BUILTIN_FALLBACK;
  const suffix = '（副本）';
  const base = String(builtin.name ?? '').trim() || PERSONA_BUILTIN_FALLBACK.name;
  const room = Math.max(1, LLM_PERSONA_NAME_MAX - charLength(suffix));
  return {
    id: '',
    name: `${Array.from(base).slice(0, room).join('')}${suffix}`,
    content: String(builtin.content ?? ''),
  };
}

import { KNOWLEDGE_IDS, normalizeSourceMap, sourceMapsMatch, normalizeSourceUsage } from './notify-llm-knowledge-view.js';
export * from './notify-llm-knowledge-view.js';
