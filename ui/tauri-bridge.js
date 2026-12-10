window.tabmind = {
  sendChat: (payload) => window.__TAURI__.core.invoke('agent_chat', { payload }),
  cancelChat: (tabId) => window.__TAURI__.core.invoke('agent_cancel', { tabId }),
  testEndpoint: (payload) => window.__TAURI__.core.invoke('agent_test_endpoint', { payload }),
  generateTitle: (payload) => window.__TAURI__.core.invoke('agent_generate_title', { payload }),
  listDir: (dirPath) => window.__TAURI__.core.invoke('fs_list_dir', { dirPath }),
  setCwd: (dirPath) => window.__TAURI__.core.invoke('fs_set_cwd', { dirPath }),
  checkLocalSpecs: (engine) => window.__TAURI__.core.invoke('local_llm_check_specs', { engine }),
  setupLocalLlm: (tabId, engine, model, options, loraAdapter) =>
    window.__TAURI__.core.invoke('local_llm_setup', { tabId, engine, model, options, loraAdapter }),
  downloadLora: (tabId, source) =>
    window.__TAURI__.core.invoke('lora_download', { tabId, source }),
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
