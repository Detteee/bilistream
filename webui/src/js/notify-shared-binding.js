// Shared editor identity is data normalization; importing it needs no DOM or client.
export function sharedBinding(value) {
  const source = value?.shared_edit?.binding ?? value?.sharedEdit?.binding ?? value?.binding ?? value;
  if (!source || typeof source.writer !== 'string' || !source.writer.trim()
    || source.writer.length > 128 || /[\u0000-\u0020\u007f]/.test(source.writer)
    || typeof source.namespace !== 'string' || !/^[a-f0-9]{64}$/.test(source.namespace)) return null;
  return Object.freeze({ writer: source.writer, namespace: source.namespace });
}

export function sameSharedBinding(left, right) {
  const first = sharedBinding(left);
  const second = sharedBinding(right);
  return Boolean(first && second && first.writer === second.writer && first.namespace === second.namespace);
}

export function sharedEdit(value) {
  const source = value?.shared_edit ?? value?.sharedEdit;
  const binding = sharedBinding(source);
  return binding && source?.version === 1 && source.writer === binding.writer
    ? { version: 1, writable: source.writable === true, writer: binding.writer, binding }
    : null;
}
