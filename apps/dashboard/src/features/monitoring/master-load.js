import { counterRate } from '../../shared/charts/history-series.js';

export function masterSample(node, previous, now) {
  const time = Date.parse(node.sampled);
  if (!Number.isFinite(time) || time < now - 90000 || time > now + 5000) return null;
  const valid = value => Number.isFinite(value) && value >= 0;
  const rate = key => previous && previous.uid === node.uid && valid(previous[key]) && valid(node[key])
    ? counterRate(node[key], previous[key], time - previous.time, 90000) : null;
  const percent = (used, total) => valid(used) && Number.isFinite(total) && total > 0 ? used / total * 100 : null;
  return {
    uid: node.uid, time, rx: node.rx, tx: node.tx,
    cpu: percent(node.usedCpu, node.cpu * 1e9),
    memory: percent(node.usedMemory, node.memory),
    rxRate: rate('rx'), txRate: rate('tx')
  };
}
