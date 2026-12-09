
// maxTokens는 <input type="number">의 .value가 항상 string이므로
// Rust(Option<u32>)로 보내기 전에 반드시 정수로 정규화한다.
const DEFAULT_MAX_TOKENS = 4096;
const MAX_TOKENS_CAP = 200000;

function normalizeMaxTokens(v) {
  let n;
  if (typeof v === 'number') {
    n = Number.isFinite(v) ? Math.trunc(v) : NaN;
  } else {
    // 콤마/공백만 제거. 소수점은 parseInt가 자연 절단(8192.7 -> 8192).
    n = parseInt(String(v ?? '').replace(/[,\s]/g, ''), 10);
  }
  // 0, 음수, NaN, Infinity 는 전부 기본값으로 되돌린다.
  if (!Number.isFinite(n) || n <= 0) return DEFAULT_MAX_TOKENS;
  return Math.min(n, MAX_TOKENS_CAP);
}

let state = {
  activeTabId: null,
  tabs: [],
};

let busyTabIds = new Set();

let defaultConfig = {
  persona: '당신은 유능한 한국어 AI 어시스턴트입니다. 필요할 때 로컬 PC 도구를 사용해 작업을 정확히 수행하세요.',
  baseUrl: 'https://opencode.ai/zen/go/v1',
  model: 'deepseek-v4.1-flash',
  apiKey: 'oc_sk_49c016ed4a89_BSa48CA3n-XqS_Otu4SE3VCmM3eOisNH',
  maxTokens: 4096,
  enableTools: true,
};

function createDefaultTab(index = 1) {
  return {
    id: `tab-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
    title: `에이전트 ${index}`,
    persona: defaultConfig.persona,
    baseUrl: defaultConfig.baseUrl,
    model: defaultConfig.model,
    apiKey: defaultConfig.apiKey,
    maxTokens: defaultConfig.maxTokens,
    enableTools: defaultConfig.enableTools,
    messages: [],
  };
}

function getActiveTab() {
  return state.tabs.find((t) => t.id === state.activeTabId) || state.tabs[0];
}

async function persist() {
  await window.tabmind.saveState(state);
}

function renderTabs() {
  const container = document.getElementById('tabs-container');
  container.innerHTML = '';

  for (const tab of state.tabs) {
    const el = document.createElement('div');
    el.className = `tab ${tab.id === state.activeTabId ? 'active' : ''}`;
    el.onclick = () => {
      state.activeTabId = tab.id;
      renderAll();
      persist();
    };

    const title = document.createElement('span');
    title.className = 'tab-title';
    title.textContent = tab.title || '새 탭';
    el.appendChild(title);

    if (state.tabs.length > 1) {
      const closeBtn = document.createElement('button');
      closeBtn.className = 'tab-close';
      closeBtn.textContent = '×';
      closeBtn.onclick = (e) => {
        e.stopPropagation();
        state.tabs = state.tabs.filter((t) => t.id !== tab.id);
        if (state.activeTabId === tab.id) {
          state.activeTabId = state.tabs[0]?.id || null;
        }
        renderAll();
        persist();
      };
      el.appendChild(closeBtn);
    }

    container.appendChild(el);
  }
}

function renderMessages() {
  const tab = getActiveTab();
  const box = document.getElementById('messages');
  box.innerHTML = '';

  if (!tab) return;

  for (const m of tab.messages) {
    const div = document.createElement('div');
    div.className = `msg ${m.role}`;
    div.textContent = m.content;
    box.appendChild(div);
  }
  box.scrollTop = box.scrollHeight;
}

function renderSettings() {
  const tab = getActiveTab();
  if (!tab) return;

  document.getElementById('cfg-title').value = tab.title;
  document.getElementById('cfg-persona').value = tab.persona;
  document.getElementById('cfg-baseurl').value = tab.baseUrl;
  document.getElementById('cfg-model').value = tab.model;
  document.getElementById('cfg-apikey').value = tab.apiKey;
  document.getElementById('cfg-maxtokens').value = tab.maxTokens;
  document.getElementById('cfg-tools').checked = !!tab.enableTools;
  document.getElementById('test-status').textContent = '';

  const isBusy = busyTabIds.has(tab.id);
  document.getElementById('send-btn').disabled = isBusy;
  document.getElementById('send-btn').textContent = isBusy ? '실행 중...' : '전송';
  const stopBtn = document.getElementById('stop-btn');
  if (stopBtn) stopBtn.style.display = isBusy ? 'inline-block' : 'none';
}

function renderAll() {
  renderTabs();
  renderMessages();
  renderSettings();
}

// Bind settings inputs
function bindSettings() {
  const bind = (id, key, isBool = false) => {
    const el = document.getElementById(id);
    el.addEventListener('input', () => {
      const tab = getActiveTab();
      if (!tab) return;
      if (isBool) tab[key] = el.checked;
      else if (key === 'maxTokens') tab[key] = normalizeMaxTokens(el.value);
      else tab[key] = el.value;
      if (key === 'title') renderTabs();
      persist();
    });
    if (isBool) {
      el.addEventListener('change', () => {
        const tab = getActiveTab();
        if (!tab) return;
        tab[key] = el.checked;
        persist();
      });
    }
  };

  bind('cfg-title', 'title');
  bind('cfg-persona', 'persona');
  bind('cfg-baseurl', 'baseUrl');
  bind('cfg-model', 'model');
  bind('cfg-apikey', 'apiKey');
  bind('cfg-maxtokens', 'maxTokens');
  bind('cfg-tools', 'enableTools', true);
}

// New Tab
document.getElementById('new-tab-btn').addEventListener('click', () => {
  const tab = createDefaultTab(state.tabs.length + 1);
  state.tabs.push(tab);
  state.activeTabId = tab.id;
  renderAll();
  persist();
});

// Clear Chat
document.getElementById('clear-chat-btn').addEventListener('click', () => {
  const tab = getActiveTab();
  if (!tab) return;
  tab.messages = [];
  renderMessages();
  persist();
});

// Test Endpoint
document.getElementById('test-btn').addEventListener('click', async () => {
  const tab = getActiveTab();
  const statusEl = document.getElementById('test-status');
  statusEl.textContent = '연결 확인 중...';
  const res = await window.tabmind.testEndpoint({
    baseUrl: tab.baseUrl,
    apiKey: tab.apiKey,
  });
  if (res.ok) {
    statusEl.textContent = `연결 성공! 모델: ${res.models.join(', ') || '(목록 없음)'}`;
    statusEl.style.color = '#3fb950';
  } else {
    statusEl.textContent = `연결 실패: ${res.error}`;
    statusEl.style.color = '#f85149';
  }
});

// Send Chat
async function submitChat() {
  const tab = getActiveTab();
  const input = document.getElementById('prompt-input');
  const text = input.value.trim();
  if (!text || !tab || busyTabIds.has(tab.id)) return;

  input.value = '';
  tab.messages.push({ role: 'user', content: text });
  busyTabIds.add(tab.id);
  renderAll();
  persist();

  try {
    const historyForApi = tab.messages.filter((m) => m.role === 'user' || m.role === 'assistant');
    const res = await window.tabmind.sendChat({
      tabId: tab.id,
      config: {
        persona: tab.persona,
        baseUrl: tab.baseUrl,
        model: tab.model,
        apiKey: tab.apiKey,
        maxTokens: normalizeMaxTokens(tab.maxTokens),
        enableTools: tab.enableTools,
      },
      messages: historyForApi,
    });
    tab.messages.push({ role: 'assistant', content: res.content || '(빈 응답)' });
  } catch (err) {
    tab.messages.push({ role: 'error', content: `오류: ${err.message}` });
  } finally {
    busyTabIds.delete(tab.id);
    renderAll();
    persist();
  }
}

// P10: 중단 버튼 — 진행 중인 탭의 에이전트 루프를 즉시 멈춘다.
document.getElementById('stop-btn').addEventListener('click', async () => {
  const tab = getActiveTab();
  if (!tab) return;
  try {
    await window.tabmind.cancelChat(tab.id);
  } catch (err) {
    tab.messages.push({ role: 'error', content: `중단 요청 실패: ${err.message}` });
    renderAll();
    persist();
  }
});

document.getElementById('chat-form').addEventListener('submit', (e) => {
  e.preventDefault();
  submitChat();
});

document.getElementById('prompt-input').addEventListener('keydown', (e) => {
  // 한글/중국어/일어 IME 조합 중 Enter는 "조합 확정"이므로 전송하지 않는다.
  if (e.isComposing || e.keyCode === 229) return;
  if (e.key === 'Enter' && !e.shiftKey) {
    e.preventDefault();
    submitChat();
  }
});

// Tool call live events
window.tabmind.onAgentEvent((ev) => {
  const tab = state.tabs.find((t) => t.id === ev.tabId);
  if (!tab) return;
  if (ev.type === 'tool_call') {
    tab.messages.push({
      role: 'tool',
      content: `[Tool Call] ${ev.name}(${JSON.stringify(ev.args)})`,
    });
  } else if (ev.type === 'tool_result') {
    tab.messages.push({
      role: 'tool',
      content: `[Tool Result] ${ev.name}:\n${ev.result}`,
    });
  } else if (ev.type === 'cancelled') {
    tab.messages.push({ role: 'error', content: `⏹ 중단됨 (step ${ev.step})` });
  } else if (ev.type === 'trim') {
    console.warn(`[context] 오래된 메시지 ${ev.dropped}개 트리밍됨`);
  } else if (ev.type === 'retry') {
    console.warn(`[retry] ${ev.attempt}/${ev.max} — ${ev.reason}`);
  }
  if (tab.id === state.activeTabId) {
    renderMessages();
  }
  persist();
});

// Init
(async () => {
  const loadedConfig = await window.tabmind.loadConfig();
  if (loadedConfig && typeof loadedConfig === 'object') {
    defaultConfig = { ...defaultConfig, ...loadedConfig };
  }
  const saved = await window.tabmind.loadState();
  if (saved && Array.isArray(saved.tabs) && saved.tabs.length > 0) {
    state = {
      ...saved,
      tabs: saved.tabs.map((tab) => ({
        ...defaultConfig,
        ...tab,
        // 저장값이 없던 키만 기본값으로 채운다 (모델/페르소나/키 보존)
        maxTokens: normalizeMaxTokens(tab.maxTokens ?? defaultConfig.maxTokens),
      })),
    };
  } else {
    const first = createDefaultTab(1);
    state = { activeTabId: first.id, tabs: [first] };
  }
  bindSettings();
  renderAll();
})();
