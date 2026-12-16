export function balancerName(hostname) {
  return hostname.split('.')[0].slice(3);
}
