export async function request(path, options, t, onUnauthorized) {
  const response = await fetch(path, options);
  if (response.status === 401 && path !== '/api/login') onUnauthorized();
  if (!response.ok) {
    const message = await response.text();
    const code = response.headers.get('content-type')?.includes('application/json')
      ? parseErrorCode(message) : undefined;
    throw Object.assign(new Error(code || message || t('Request failed ({status})', { status: response.status })), { status: response.status });
  }
  return response.status === 204 || response.status === 202 ? null : response.json();
}

function parseErrorCode(message) {
  try { return JSON.parse(message)?.code; } catch { return undefined; }
}
