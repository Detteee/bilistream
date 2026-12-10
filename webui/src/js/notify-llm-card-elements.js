export function setHidden(el, hidden) {
  if (el) el.hidden = hidden;
}

export function setText(el, text) {
  if (el) el.textContent = text;
}

export function selectOptions(doc, values, labels, current) {
  return values.map(value => {
    const option = doc.createElement('option');
    option.value = value;
    option.textContent = labels[value] || value;
    option.selected = value === current;
    return option;
  });
}

export function field(doc, labelFor, labelText, control, help, helpId) {
  const group = doc.createElement('div');
  group.className = 'control-group';
  const label = doc.createElement('label');
  label.setAttribute('for', labelFor);
  label.textContent = labelText;
  group.append(label, control);
  if (help) {
    const small = doc.createElement('small');
    small.className = 'settings-help-text';
    small.id = helpId;
    small.textContent = help;
    group.append(small);
  }
  return group;
}

export function textInput(doc, id, className, value, placeholder) {
  const input = doc.createElement('input');
  input.type = 'text';
  input.id = id;
  input.className = className;
  input.value = value;
  if (placeholder) input.placeholder = placeholder;
  input.spellcheck = false;
  return input;
}

export function numberInput(doc, id, className, value, min, max) {
  const input = doc.createElement('input');
  input.type = 'number';
  input.id = id;
  input.className = className;
  input.value = String(value);
  input.min = String(min);
  input.max = String(max);
  return input;
}

export function selectInput(doc, id, className, values, labels, current) {
  const select = doc.createElement('select');
  select.id = id;
  select.className = className;
  select.append(...selectOptions(doc, values, labels, current));
  select.value = values.includes(current) ? current : values[0];
  return select;
}

export function badge(doc, id, text, className = 'cluster-badge') {
  const span = doc.createElement('span');
  span.id = id;
  span.className = className;
  span.textContent = text;
  return span;
}

// 每个开关画进它那一页的容器；某页没有容器（旧页面、测试桩）就落回总表。
export function compactField(doc, id, labelText, control, className = 'notify-llm-model-field') {
  const wrap = doc.createElement('label');
  wrap.className = className;
  wrap.setAttribute('for', id);
  const span = doc.createElement('span');
  span.className = 'notify-llm-model-field-label';
  span.textContent = labelText;
  wrap.append(span, control);
  return wrap;
}

