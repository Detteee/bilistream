import { learnedText, learnedTitle, learnedDeadlineLabel, learnedRelayContext, validLearnedContent, learnedChatFact, learnedSourceReady, learnedSourceMessages } from './notify-learned-model.js';
import { formatUtc8 } from './notify-state.js';

function node(doc, tag, text, className) {
  const value = doc.createElement(tag);
  if (text != null) value.textContent = text;
  if (className) value.className = className;
  return value;
}

export function learnedSourceRecord(doc, item, open = false) {
  const section = node(doc, 'section', null, 'notify-learned-source-record');
  section.append(node(doc, 'h5', '完整聊天原文'));
  const messages = learnedSourceMessages(item);
  if (!messages.length) {
    const text = item.content?.source_record
      ? '完整原文尚未读取，暂不能允许引用。'
      : '历史聊天提案未保存完整原文，目前无法允许引用或编辑建议。';
    section.append(node(doc, 'p', text, 'settings-help-text'));
    return section;
  }
  section.append(node(doc, 'p', '以下是本次提取实际使用的有限聊天记录；转播背景单独展示，不能证明聊天内容。', 'settings-help-text'));
  const capacity = item.source_review?.capacity;
  if (capacity) {
    const values = [['reply','回答'],['tool','工具查询'],['comparison','学习比较']];
    const measured = values.filter(([key]) => Number.isSafeInteger(capacity[key]?.chars)
      && Number.isSafeInteger(capacity[key]?.limit) && typeof capacity[key]?.fits === 'boolean');
    if (measured.length === values.length) {
      const message = capacity.reply.fits
        ? '完整原文尺寸满足单独引用要求；采用后仍按来源权限和本次检索选择。'
        : '完整原文已保存；当前过长，不会自动用于回答。';
      section.append(node(doc, 'p', message, 'settings-help-text'));
      section.append(node(doc, 'p', measured.map(([key,label]) => `${label} ${capacity[key].chars} / ${capacity[key].limit} 字符${capacity[key].fits ? '' : '（超出）'}`).join(' · '), 'settings-help-text'));
      section.append(node(doc, 'p', '以上按本条目单独引用计算；同一窗口多条修订合并后仍按完整材料计算。', 'settings-help-text'));
    }
  }
  const disclosure = node(doc, 'details', null, 'disclosure-panel disclosure-panel--detail notify-learned-source-window');
  disclosure.dataset.learnedDisclosure = 'source';
  disclosure.open = open;
  disclosure.append(node(doc, 'summary', '查看完整聊天原文（' + messages.length + ' 条）'));
  for (const message of messages) {
    const row = node(doc, 'article', null, 'notify-learned-source-message');
    row.append(node(doc, 'p', message.label, 'settings-help-text'));
    if (message.cited) row.append(node(doc, 'small', '提案引用', 'notify-learned-source-citation'));
    const quote = node(doc, 'blockquote', message.text);
    row.append(quote);
    if (message.reply) row.append(node(doc, 'p', message.reply, 'settings-help-text'));
    const context = learnedRelayContext(message);
    if (context) {
      const background = node(doc, 'aside', null, 'notify-learned-source-context');
      background.append(node(doc, 'p', context.label, 'settings-help-text'),node(doc, 'p', context.title, 'notify-learned-text'));
      row.append(background);
    }
    disclosure.append(row);
  }
  section.append(disclosure);
  return section;
}

export function learnedEvidence(doc, evidence, title = '来源') {
  const section = node(doc, 'section', null, 'notify-learned-sources');
  section.append(node(doc, 'h5', title));
  for (const source of evidence || []) {
    const quote = node(doc, 'blockquote', source.excerpt || '来源正文未提供');
    const label = source.source?.label || ({
      message: '原会话消息', web: '公开网页', administrator: '管理员', operator: '人工编写',
    }[source.source?.kind] || '原始来源');
    quote.append(node(doc, 'footer', `${label}${source.observed_at ? ` · ${formatUtc8(source.observed_at)}` : ''}`));
    if (source.source?.kind === 'web') {
      try {
        const url = new URL(source.source.url);
        if (['https:', 'http:'].includes(url.protocol)) {
          const link = node(doc, 'a', url.hostname, 'notify-learned-source-link');
          link.href = url.href;
          link.target = '_blank';
          link.rel = 'noopener noreferrer';
          quote.append(link);
        }
      } catch { /* An unavailable source link does not hide its evidence. */ }
    }
    section.append(quote);
    const context = learnedRelayContext(source);
    if (context) {
      const background = node(doc, 'aside');
      background.append(node(doc, 'p', context.label, 'settings-help-text'),
        node(doc, 'p', context.title, 'notify-learned-text'));
      section.append(background);
    }
  }
  if (!evidence?.length) section.append(node(doc, 'p', '没有可显示的来源摘录。', 'settings-help-text'));
  return section;
}

function contentSection(doc, item, heading) {
  const section = node(doc, 'section', null, 'notify-learned-revision');
  section.append(node(doc, 'h5', heading), node(doc, 'strong', learnedTitle(item)));
  if (learnedChatFact(item)) {
    section.append(node(doc, 'h5', '模型建议（不作为引用）'));
  }
  section.append(node(doc, 'p', learnedText(item), 'notify-learned-text'));
  const deadline = learnedDeadlineLabel(item);
  if (deadline) section.append(node(doc, 'p', deadline, 'settings-help-text'));
  if (item.kind === 'term' && item.content.aliases.length) {
    section.append(node(doc, 'p', `同义称呼：${item.content.aliases.join('、')}`, 'settings-help-text'));
  }
  if (learnedChatFact(item) && item.source_review) section.append(learnedSourceRecord(doc,item));
  section.append(learnedEvidence(doc, item.evidence));
  return section;
}

export function replacementReady(item, replacement) {
  const target = replacement?.item;
  return Boolean(item?.replaces && target && !replacement.loading && !replacement.error
    && target.id === item.replaces.id && target.revision === item.replaces.revision
    && target.state === 'enabled' && target.kind === item.kind
    && learnedSourceReady(target)
    && learnedChatFact(target) === learnedChatFact(item)
    && JSON.stringify(target.audience) === JSON.stringify(item.audience));
}

export function learnedReplacement(doc, item, replacement) {
  const section = node(doc, 'section', null, 'notify-learned-replacement');
  section.append(node(doc, 'h5', '本次更正'));
  if (!replacementReady(item, replacement)) {
    const text = replacement?.loading ? '正在读取被替换的原修订…'
      : replacement?.error || '原修订尚未核对，请重新读取后再确认。';
    section.append(node(doc, 'p', text, 'settings-help-text is-invalid'));
    section.append(contentSection(doc, item, '本次提案'));
    return section;
  }
  section.append(node(doc, 'p', '确认后，以本次提案替换下列原内容。', 'settings-help-text'));
  const comparison = node(doc, 'div', null, 'notify-learned-comparison');
  comparison.append(contentSection(doc, replacement.item, `原内容 · 修订 ${replacement.item.revision}`),
    contentSection(doc, item, '本次提案'));
  section.append(comparison);
  return section;
}

export function learnedHistory(doc, item) {
  if (!Array.isArray(item.prior) || !item.prior.length) return null;
  const details = node(doc, 'details', null, 'disclosure-panel disclosure-panel--detail');
  details.dataset.learnedDisclosure = 'history';
  details.append(node(doc, 'summary', `历史修订（${Math.min(item.prior.length, 4)}）`));
  for (const prior of item.prior.slice(-4).reverse()) {
    const content = prior.content;
    if (!Number.isSafeInteger(prior.revision) || !validLearnedContent(content?.kind, content?.content)) {
      details.append(node(doc, 'p', '这条历史修订未读取完整。', 'settings-help-text'));
      continue;
    }
    const previous = { ...content, evidence: Array.isArray(prior.evidence) ? prior.evidence : [] };
    const heading = `修订 ${prior.revision}${prior.updated_at ? ` · ${formatUtc8(prior.updated_at)}` : ''}`;
    details.append(contentSection(doc, previous, heading));
  }
  return details;
}
