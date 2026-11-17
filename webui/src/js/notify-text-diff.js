export function changeDiff(before = '', after = '') {
  const originalBefore=String(before).split('\n');
  const originalAfter=String(after).split('\n');
  const previous = originalBefore.slice(0, 256);
  const next = originalAfter.slice(0, 256);
  const length = Array.from({length:previous.length + 1}, () => new Uint16Array(next.length + 1));
  for (let left=previous.length-1;left>=0;left--) for (let right=next.length-1;right>=0;right--) {
    length[left][right] = previous[left] === next[right] ? length[left+1][right+1]+1 : Math.max(length[left+1][right],length[left][right+1]);
  }
  const rows=[];
  let left=0; let right=0;
  while (left < previous.length || right < next.length) {
    if (left < previous.length && right < next.length && previous[left] === next[right]) rows.push({kind:'same',text:previous[left++]}), right++;
    else if (left < previous.length && (right === next.length || length[left+1][right] >= length[left][right+1])) rows.push({kind:'removed',text:previous[left++]});
    else rows.push({kind:'added',text:next[right++]});
  }
  if(originalBefore.length>256||originalAfter.length>256)rows.push({kind:'same',text:'差异仅显示前 256 行；完整当前内容请在编辑区查看。'});
  return rows;
}
