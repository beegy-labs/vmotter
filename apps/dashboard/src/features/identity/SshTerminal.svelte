<script>
  import { onMount } from 'svelte';
  import { Terminal } from '@xterm/xterm';
  import { FitAddon } from '@xterm/addon-fit';
  import '@xterm/xterm/css/xterm.css';

  let { instance, t, close } = $props();
  let dialog;
  let viewport;
  let status = $state('Connecting');

  onMount(() => {
    dialog.showModal();
    const terminal = new Terminal({
      cursorBlink: true,
      fontSize: 14,
      scrollback: 2000,
      theme: { background: '#11251e', foreground: '#ebf5e9' }
    });
    const fit = new FitAddon();
    terminal.loadAddon(fit);
    terminal.open(viewport);
    fit.fit();
    const url = new URL(`/api/instances/${instance.id}/ssh`, location.href);
    url.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';
    url.searchParams.set('rows', terminal.rows);
    url.searchParams.set('cols', terminal.cols);
    const socket = new WebSocket(url);
    socket.binaryType = 'arraybuffer';
    socket.onopen = () => { terminal.focus(); };
    socket.onmessage = ({ data }) => {
      if (data === 'ready') status = 'Connected';
      if (data instanceof ArrayBuffer) terminal.write(new Uint8Array(data));
    };
    let failed = false;
    socket.onerror = () => {
      failed = true;
      status = 'Connection failed. Try again after the VM finishes starting.';
    };
    socket.onclose = ({ code }) => {
      status = failed || code === 1011 || code === 1006
        ? 'Connection failed. Try again after the VM finishes starting.'
        : 'Disconnected';
    };
    terminal.onData((data) => {
      if (socket.readyState === WebSocket.OPEN && socket.bufferedAmount < 65536) socket.send(data);
    });
    return () => {
      socket.onopen = socket.onmessage = socket.onerror = socket.onclose = null;
      socket.close();
      terminal.dispose();
    };
  });
</script>

<dialog bind:this={dialog} onclose={close} aria-labelledby="ssh-title">
  <header>
    <div>
      <h2 id="ssh-title">SSH · {instance.name}</h2>
      <p role="status">{t(status)}</p>
    </div>
    <button class="secondary" type="button" onclick={() => dialog.close()}>{t('Close terminal')}</button>
  </header>
  <div class="viewport" bind:this={viewport}></div>
</dialog>

<style>
  dialog { width: min(1000px, calc(100vw - 2rem)); max-width: none; padding: 1rem; }
  header { display: flex; justify-content: space-between; align-items: center; gap: 1rem; margin-bottom: 1rem; }
  h2, p { margin: 0; }
  p { margin-top: 0.25rem; }
  .viewport { height: min(60vh, 640px); padding: 0.75rem; background: #11251e; border-radius: 0.5rem; }
</style>
