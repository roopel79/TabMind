window.tabmind = {
  sendChat: (payload) => window.__TAURI__.core.invoke('agent_chat', { payload }),
  cancelChat: (tabId) => window.__TAURI__.core.invoke('agent_cancel', { tabId }),
  testEndpoint: (payload) => window.__TAURI__.core.invoke('agent_test_endpoint', { payload }),
  loadConfig: () => window.__TAURI__.core.invoke('config_load'),
  loadState: () => window.__TAURI__.core.invoke('state_load'),
  saveState: (state) => window.__TAURI__.core.invoke('state_save', { state }),
  onAgentEvent: (callback) => {
    const unlistenPromise = window.__TAURI__.event.listen('agent:event', (event) => {
      callback(event.payload);
    });
    return () => {
      unlistenPromise.then((unlisten) => unlisten());
    };
  },
};
