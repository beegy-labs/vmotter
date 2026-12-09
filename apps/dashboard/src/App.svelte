<script>
  import { onMount } from 'svelte';

  let username = $state('admin');
  let password = $state('');
  let workers = $state([]);
  let jobs = $state([]);
  let host = $state('');
  let image = $state('');
  let name = $state('');
  let requestId = $state('');
  let error = $state('');
  let connected = $state(false);
  let busy = $state(false);
  let refreshing = false;
  let images = $derived(workers.find((worker) => worker.name === host)?.images ?? []);

  async function api(path, options = {}) {
    const response = await fetch(path, options);
    if (response.status === 401 && path !== '/api/login') {
      connected = false;
      jobs = [];
    }
    if (!response.ok) throw new Error((await response.text()) || `Request failed (${response.status})`);
    return response.json();
  }

  async function connect(event) {
    event.preventDefault();
    if (busy) return;
    busy = true;
    error = '';
    try {
      await api('/api/login', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ username, password })
      });
      password = '';
      await loadDashboard();
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  async function loadDashboard() {
    const [nextWorkers, nextJobs] = await Promise.all([api('/api/workers'), api('/api/jobs')]);
    workers = nextWorkers;
    jobs = nextJobs;
    host = workers[0]?.name ?? '';
    image = workers[0]?.images[0] ?? '';
    connected = true;
  }

  async function signOut() {
    if (busy) return;
    busy = true;
    try {
      await api('/api/logout', { method: 'POST' });
      connected = false;
      jobs = [];
      workers = [];
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  async function refresh() {
    if (!connected || refreshing || busy) return;
    refreshing = true;
    try {
      jobs = await api('/api/jobs');
    } catch (failure) {
      error = failure.message;
    } finally {
      refreshing = false;
    }
  }

  async function create(event) {
    event.preventDefault();
    if (busy) return;
    busy = true;
    error = '';
    requestId ||= crypto.randomUUID();
    try {
      await api('/api/jobs', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ request_id: requestId, host, image, name })
      });
      requestId = '';
      name = '';
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
      await refresh();
    }
  }

  async function retry(id) {
    if (busy) return;
    busy = true;
    error = '';
    try {
      await api(`/api/jobs/${id}/run`, { method: 'POST' });
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
      await refresh();
    }
  }

  onMount(() => {
    loadDashboard().catch(() => {});
    const timer = setInterval(refresh, 2500);
    return () => clearInterval(timer);
  });
</script>

<main>
  <header>
    <h1>VMOtter Admin</h1>
    {#if connected}<button type="button" onclick={signOut} disabled={busy}>Sign out</button>{/if}
  </header>
  {#if error}<p class="error" role="alert">{error}</p>{/if}
  {#if !connected}
    <form onsubmit={connect}>
      <label>Username <input bind:value={username} autocomplete="username" required /></label>
      <label>Password <input type="password" bind:value={password} autocomplete="current-password" required /></label>
      <button disabled={busy}>Sign in</button>
    </form>
  {:else}
    <section>
      <h2>Create VM</h2>
      <form onsubmit={create}>
        <label>Worker
          <select bind:value={host} onchange={() => { image = images[0] ?? ''; requestId = ''; }} required>
            {#each workers as worker}<option value={worker.name}>{worker.name}</option>{/each}
          </select>
        </label>
        <label>Image
          <select bind:value={image} onchange={() => (requestId = '')} required>
            {#each images as option}<option value={option}>{option}</option>{/each}
          </select>
        </label>
        <label>Name <input bind:value={name} oninput={() => (requestId = '')} maxlength="41" required /></label>
        <button disabled={busy || !host || !image}>Create</button>
      </form>
    </section>
    <section>
      <h2>Jobs</h2>
      {#if jobs.length === 0}<p>No VM creation requests yet.</p>{:else}
        <div class="table">
          <table>
            <thead><tr><th>VM</th><th>Worker</th><th>Image</th><th>Status</th><th>VM UUID</th><th>Private DNS</th><th>Action</th></tr></thead>
            <tbody>
              {#each jobs as job (job.id)}
                <tr>
                  <td>{job.name}</td><td>{job.host}</td><td>{job.image}</td><td>{job.status}</td>
                  <td><code>{job.result?.id ?? '—'}</code></td>
                  <td><code>{job.dns_name ?? '—'}</code>{#if job.private_ip}<br />{job.private_ip}{/if}</td>
                  <td>{#if ['queued', 'failed', 'running'].includes(job.status)}<button type="button" onclick={() => retry(job.id)} disabled={busy}>Retry</button>{/if}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>
  {/if}
</main>

<style>
  :global(*) { box-sizing: border-box; }
  :global(body) { margin: 0; background: #f4f7f8; color: #13242c; font: 16px/1.5 system-ui, sans-serif; }
  main { max-width: 72rem; margin: auto; padding: 2rem clamp(1rem, 4vw, 3rem); }
  header { display: flex; align-items: center; justify-content: space-between; gap: 1rem; }
  h1 { font-size: 2rem; letter-spacing: -.04em; }
  h2 { margin-top: 0; font-size: 1.2rem; }
  section, form { border: 1px solid #cbd8dd; border-radius: .7rem; padding: 1rem; margin: 1rem 0; background: white; }
  form { display: flex; flex-wrap: wrap; align-items: end; gap: .8rem; }
  section form { padding: 0; margin: 0; border: none; }
  label { display: grid; gap: .3rem; font-size: .9rem; font-weight: 600; }
  input, select, button { min-height: 2.4rem; border: 1px solid #91a4ad; border-radius: .35rem; padding: .35rem .65rem; font: inherit; }
  button { background: #123b44; color: white; cursor: pointer; }
  button:disabled { opacity: .55; cursor: default; }
  .error { padding: .65rem 1rem; background: #fee8e7; color: #790f12; border-radius: .4rem; }
  .table { overflow: auto; }
  table { border-collapse: collapse; width: 100%; text-align: left; }
  th, td { padding: .6rem .45rem; border-bottom: 1px solid #e3eaee; }
</style>
