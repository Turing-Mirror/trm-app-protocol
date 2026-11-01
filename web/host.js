(() => {
  const boot = window.__TRM_HOST_BOOT__;
  if (!boot || window.parent === window) return;
  document.documentElement.dataset.trmHost = 'embedded';
  const callbacks = new Map(), listeners = new Map(), pending = new Map();
  let sequence = 0, port;
  let connected;
  const ready = new Promise(resolve => { connected = resolve; });
  function request(command, args = {}) {
    return ready.then(() => new Promise((resolve, reject) => {
      const id = ++sequence;
      const timer = setTimeout(() => { pending.delete(id); reject(new Error('Host request timed out')); }, 120000);
      pending.set(id, { resolve, reject, timer });
      port.postMessage({ type: 'invoke', id, command, args });
    }));
  }
  window.addEventListener('message', function handshake(event) {
    if (event.source !== window.parent || event.origin !== boot.parentOrigin || event.data?.type !== 'trm-host-connect' || event.data.session !== boot.session || !event.ports[0]) return;
    window.removeEventListener('message', handshake);
    port = event.ports[0];
    port.onmessage = event => {
      const message = event.data;
      if (message.type === 'result') {
        const call = pending.get(message.id); if (!call) return;
        clearTimeout(call.timer); pending.delete(message.id);
        message.error ? call.reject(new Error(message.error.message ?? message.error)) : call.resolve(message.result);
      } else if (message.type === 'event') {
        for (const [id, listener] of listeners) if (listener.event === message.event) callbacks.get(listener.handler)?.({event:message.event,id,payload:message.payload});
      } else if (message.type === 'navigate') { location.hash = message.hash; }
    };
    port.start(); connected();
  });
  const events = { unregisterListener(_event, id) { const old=listeners.get(id); if(old) callbacks.delete(old.handler); listeners.delete(id); } };
  const internals = {
    metadata: {currentWindow:{label:boot.window ?? 'main'},currentWebview:{label:boot.window ?? 'main'}},
    transformCallback(callback, once = false) { const id=++sequence;callbacks.set(id, once ? value => {callbacks.delete(id);callback(value);} : callback);return id; },
    unregisterCallback(id) { callbacks.delete(id); },
    convertFileSrc(path) { return boot.assetBase + encodeURIComponent(path); },
    async invoke(command,args={}) {
      if(command === 'plugin:event|listen') {const id=++sequence;listeners.set(id,{event:args.event,handler:args.handler});try{await request('host.listen',{event:args.event});}catch(error){listeners.delete(id);throw error;}return id;}
      if(command === 'plugin:event|unlisten') {listeners.delete(args.eventId);return;}
      if(command === 'plugin:window|is_maximized' || command === 'plugin:window|is_fullscreen') return false;
      if(command === 'plugin:window|scale_factor') return devicePixelRatio;
      if(command === 'plugin:window|inner_size') return {width:innerWidth,height:innerHeight};
      if(command === 'plugin:window|start_dragging') return;
      return request(command,args);
    },
  };
  window.__TRM_HOST__ = { internals, events };
  // Ordinary browser frames have no native globals. Keep feature detection
  // compatible there; leave any native, read-only objects untouched.
  if (!window.__TAURI_INTERNALS__) window.__TAURI_INTERNALS__ = internals;
  if (!window.__TAURI_EVENT_PLUGIN_INTERNALS__) window.__TAURI_EVENT_PLUGIN_INTERNALS__ = events;
  window.parent.postMessage({type:'trm-host-ready',session:boot.session},boot.parentOrigin);
})();
