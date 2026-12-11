
// maxTokens는 <input type="number">의 .value가 항상 string이므로
// Rust(Option<u32>)로 보내기 전에 반드시 정수로 정규화한다.
const DEFAULT_MAX_TOKENS = 32768;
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
  maxTokens: 32768,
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

function escapeHtml(str) {
  return String(str)
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

function formatMessageHtml(text, role) {
  let html = escapeHtml(text ?? '');

  // 코드 블록 (```lang\n...\n```) + 복사 버튼
  html = html.replace(
    /```[\w-]*\n([\s\S]*?)```/g,
    '<div class="code-wrap"><button type="button" class="copy-code-btn">복사</button><pre class="md-code"><code>$1</code></pre></div>'
  );
  // 인라인 코드 (`...`)
  html = html.replace(/`([^`\n]+)`/g, '<code class="md-inline-code">$1</code>');
  // 굵은 글씨 (**...**)
  html = html.replace(/\*\*([^*\n]+)\*\*/g, '<strong class="md-bold">$1</strong>');
  // 제목 (#, ##, ###)
  html = html.replace(/^(#{1,3})\s+(.+)$/gm, '<span class="md-heading">$2</span>');

  if (role === 'console') {
    html = html.replace(/^(🖥 콘솔 화면 \((?:실행|출력)\))/gm, '<span class="console-badge">$1</span>');
    html = html.replace(/^(\$ .+)$/gm, '<span class="console-cmd">$1</span>');
  }

  // 주요 상태 키워드 강조
  html = html.replace(/\b(ERROR|FAILED|FAIL|성공|완료|실패|오류|경고|WARNING|SUCCESS)\b/g, (m) => {
    if (m === 'ERROR' || m === 'FAILED' || m === 'FAIL' || m === '실패' || m === '오류') {
      return `<span class="kw-error">${m}</span>`;
    }
    if (m === 'WARNING' || m === '경고') {
      return `<span class="kw-warn">${m}</span>`;
    }
    return `<span class="kw-ok">${m}</span>`;
  });

  return html;
}

function renderMessages() {
  const tab = getActiveTab();
  const box = document.getElementById('messages');
  box.innerHTML = '';

  if (!tab) return;

  for (const m of tab.messages) {
    const div = document.createElement('div');
    div.className = `msg ${m.role}`;
    if (m.role === 'lora_recommend' && Array.isArray(m.candidates)) {
      const reasonHtml = escapeHtml(m.reason || '현재 작업에 적합한 LoRA 어댑터 추천:');
      const buttonsHtml = m.candidates
        .map(
          (c) =>
            `<button type="button" class="lora-pick-btn" data-lora-path="${escapeHtml(c.path)}" data-lora-name="${escapeHtml(c.name)}">` +
            `<strong>${escapeHtml(c.name)}</strong>` +
            `<span class="lora-pick-desc">${escapeHtml(c.description || c.path)}</span>` +
            `</button>`
        )
        .join('');
      div.innerHTML = `<div class="lora-card-title">🧩 Harness LoRA 추천</div><div class="lora-card-reason">${reasonHtml}</div><div class="lora-card-list">${buttonsHtml}</div>`;
      box.appendChild(div);
      continue;
    }
    let html = '';
    if (m.reasoning && m.reasoning.trim()) {
      html += `<details class="cot-box"><summary>💭 추론 과정 (CoT)</summary><div class="cot-body">${formatMessageHtml(m.reasoning, 'assistant')}</div></details>`;
    }
    html += formatMessageHtml(m.content, m.role);
    div.innerHTML = html;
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
  const planEl = document.getElementById('cfg-planmode');
  if (planEl) planEl.checked = !!tab.planMode;
  const ralphEl = document.getElementById('cfg-ralphloop');
  if (ralphEl) ralphEl.checked = !!tab.ralphLoop;
  const loraEl = document.getElementById('cfg-lora-adapter');
  if (loraEl) loraEl.value = tab.loraAdapter || '';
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
  bind('cfg-planmode', 'planMode', true);
  bind('cfg-ralphloop', 'ralphLoop', true);
  bind('cfg-lora-adapter', 'loraAdapter');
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
    const isFirstMessage = tab.messages.filter((m) => m.role === 'user').length === 1;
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
        planMode: !!tab.planMode,
        ralphLoop: !!tab.ralphLoop,
        ralphMaxSteps: Number(tab.ralphMaxSteps ?? defaultConfig.ralphMaxSteps) || 24,
        temperature: tab.temperature ?? defaultConfig.temperature ?? 0.65,
        repeatPenalty: tab.repeatPenalty ?? defaultConfig.repeatPenalty ?? 1.08,
        koreanOnlyPrompt: tab.koreanOnlyPrompt ?? defaultConfig.koreanOnlyPrompt ?? 'Respond strictly in natural Korean only. Never output Chinese characters (Hanja). Think in English or Korean, never in Chinese.',
      },
      messages: historyForApi,
    });
    if (tab._streamingMsg) {
      if (res.content) tab._streamingMsg.content = res.content;
      if (res.reasoning) tab._streamingMsg.reasoning = res.reasoning;
      if (!tab._streamingMsg.content) tab._streamingMsg.content = '(빈 응답)';
      tab._streamingMsg = null;
    } else {
      tab.messages.push({
        role: 'assistant',
        content: res.content || '(빈 응답)',
        reasoning: res.reasoning || '',
      });
    }

    // 첫 대화 후 기본 탭 제목이면 자동으로 제목 생성
    if (isFirstMessage && /^탭\s*\d+$/.test(tab.title.trim())) {
      window.tabmind.generateTitle({
        baseUrl: tab.baseUrl,
        model: tab.model,
        apiKey: tab.apiKey,
        prompt: text,
      }).then((newTitle) => {
        if (newTitle && newTitle.trim()) {
          tab.title = newTitle.trim();
          renderTabs();
          if (tab.id === state.activeTabId) {
            document.getElementById('cfg-title').value = tab.title;
          }
          persist();
        }
      }).catch(() => {});
    }
  } catch (err) {
    tab.messages.push({ role: 'error', content: `오류: ${err?.message || err}` });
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

// Tool call & live streaming events
window.tabmind.onAgentEvent((ev) => {
  const tab = state.tabs.find((t) => t.id === ev.tabId);
  if (!tab) return;
  if (ev.type === 'token' || ev.type === 'reasoning') {
    if (!tab._streamingMsg) {
      tab._streamingMsg = { role: 'assistant', content: '', reasoning: '' };
      tab.messages.push(tab._streamingMsg);
    }
    if (ev.type === 'token') tab._streamingMsg.content += ev.delta || '';
    else tab._streamingMsg.reasoning += ev.delta || '';
    if (tab.id === state.activeTabId) renderMessages();
    return;
  }
  if (ev.type === 'tool_call') {
    tab._streamingMsg = null;
    if (ev.name === 'recommend_lora' && ev.args && Array.isArray(ev.args.candidates)) {
      tab.messages.push({
        role: 'lora_recommend',
        reason: ev.args.reason || '',
        candidates: ev.args.candidates,
        content: '',
      });
    } else if (ev.name === 'run_command') {
      const cmd = ev.args?.command ?? JSON.stringify(ev.args);
      tab.messages.push({
        role: 'console',
        content: `🖥 콘솔 화면 (실행)\n$ ${cmd}`,
      });
    } else {
      tab.messages.push({
        role: 'tool',
        content: `[Tool Call] ${ev.name}(${JSON.stringify(ev.args)})`,
      });
    }
  } else if (ev.type === 'tool_result') {
    if (ev.name === 'run_command') {
      tab.messages.push({
        role: 'console',
        content: `🖥 콘솔 화면 (출력)\n${ev.result}`,
      });
    } else {
      tab.messages.push({
        role: 'tool',
        content: `[Tool Result] ${ev.name}:\n${ev.result}`,
      });
    }
  } else if (ev.type === 'console_log') {
    tab.messages.push({
      role: 'console',
      content: `🖥 콘솔 화면 (로컬 LLM 구축)\n${ev.message}`,
    });
  } else if (ev.type === 'round_end') {
    tab._streamingMsg = null;
  } else if (ev.type === 'cancelled') {
    tab._streamingMsg = null;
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
  loadFileExplorer();
})();

// Sidebar File Explorer
let currentExplorerPath = null;

async function loadFileExplorer(dirPath = null) {
  const pathInput = document.getElementById('files-path-input');
  const listEl = document.getElementById('files-list');
  if (!pathInput || !listEl) return;

  try {
    const res = await window.tabmind.listDir(dirPath);
    currentExplorerPath = res.path;
    pathInput.value = res.path;
    pathInput.title = res.path;
    listEl.innerHTML = '';

    if (res.parent) {
      const up = document.createElement('div');
      up.className = 'file-item is-dir';
      up.textContent = '⬆ ..';
      up.addEventListener('click', () => loadFileExplorer(res.parent));
      listEl.appendChild(up);
    }

    for (const entry of res.entries || []) {
      const item = document.createElement('div');
      item.className = `file-item ${entry.isDir ? 'is-dir' : ''}`;
      item.textContent = `${entry.isDir ? '📁' : '📄'} ${entry.name}`;
      item.title = entry.path;
      item.addEventListener('click', () => {
        if (entry.isDir) {
          loadFileExplorer(entry.path);
        } else {
          const input = document.getElementById('prompt-input');
          if (input) {
            input.value = `${input.value ? input.value + ' ' : ''}${entry.path}`;
            input.focus();
          }
        }
      });
      listEl.appendChild(item);
    }
  } catch (err) {
    listEl.innerHTML = `<div class="file-item">오류: ${escapeHtml(err.message || String(err))}</div>`;
  }
}

const refreshFilesBtn = document.getElementById('files-refresh-btn');
if (refreshFilesBtn) {
  refreshFilesBtn.addEventListener('click', () => loadFileExplorer(currentExplorerPath));
}

const filesPathInput = document.getElementById('files-path-input');
if (filesPathInput) {
  filesPathInput.addEventListener('keydown', async (e) => {
    if (e.key === 'Enter') {
      const target = filesPathInput.value.trim();
      if (!target) return;
      try {
        await window.tabmind.setCwd(target);
      } catch (_) {}
      loadFileExplorer(target);
    }
  });
}

const setCwdBtn = document.getElementById('files-setcwd-btn');
if (setCwdBtn) {
  setCwdBtn.addEventListener('click', async () => {
    const target = (filesPathInput && filesPathInput.value.trim()) || currentExplorerPath;
    if (!target) return;
    try {
      const updated = await window.tabmind.setCwd(target);
      setCwdBtn.textContent = '✓';
      setTimeout(() => { setCwdBtn.textContent = '📌'; }, 1200);
      loadFileExplorer(updated);
    } catch (err) {
      alert(`작업 폴더 변경 실패: ${err}`);
    }
  });
}

// 좌/우 사이드바 접기·펼치기
const toggleFilesBtn = document.getElementById('toggle-files-btn');
if (toggleFilesBtn) {
  toggleFilesBtn.addEventListener('click', () => {
    document.getElementById('files-pane')?.classList.toggle('collapsed');
  });
}

const toggleSettingsBtn = document.getElementById('toggle-settings-btn');
if (toggleSettingsBtn) {
  toggleSettingsBtn.addEventListener('click', () => {
    document.querySelector('.settings-pane')?.classList.toggle('collapsed');
  });
}

// 코드 블록 원클릭 복사 & 추천 LoRA 선택 적용
document.getElementById('messages')?.addEventListener('click', async (e) => {
  const loraBtn = e.target.closest('.lora-pick-btn');
  if (loraBtn) {
    const tab = getActiveTab();
    if (!tab) return;
    const rawPath = loraBtn.getAttribute('data-lora-path') || '';
    const loraName = loraBtn.getAttribute('data-lora-name') || rawPath;
    loraBtn.disabled = true;
    try {
      const localPath = await window.tabmind.downloadLora(tab.id, rawPath);
      tab.loraAdapter = localPath;
      const loraInput = document.getElementById('cfg-lora-adapter');
      if (loraInput) loraInput.value = localPath;
      tab.messages.push({
        role: 'console',
        content: `🖥 콘솔 화면 (Harness LoRA 적용)\nSUCCESS: '${loraName}' 어댑터가 현재 탭에 적용되었습니다.\n경로: ${localPath}`,
      });
      renderMessages();
      persist();
    } catch (err) {
      tab.messages.push({
        role: 'error',
        content: `LoRA 다운로드/적용 실패: ${err?.message || err}`,
      });
      renderMessages();
      persist();
    } finally {
      loraBtn.disabled = false;
    }
    return;
  }
  const btn = e.target.closest('.copy-code-btn');
  if (!btn) return;
  const codeEl = btn.parentElement?.querySelector('code');
  if (!codeEl) return;
  try {
    await navigator.clipboard.writeText(codeEl.textContent || '');
    btn.textContent = '복사됨 ✓';
    setTimeout(() => { btn.textContent = '복사'; }, 1200);
  } catch (_) {
    btn.textContent = '실패';
    setTimeout(() => { btn.textContent = '복사'; }, 1200);
  }
});

// 로컬 LLM 자동 구축 (사양 체크 -> Ollama 설치/실행 -> 모델 다운로드 -> 탭 자동 적용)
const setupLocalLlmBtn = document.getElementById('setup-local-llm-btn');
if (setupLocalLlmBtn) {
  setupLocalLlmBtn.addEventListener('click', async () => {
    const tab = getActiveTab();
    const statusEl = document.getElementById('local-llm-status');
    if (!tab || !statusEl) return;

    setupLocalLlmBtn.disabled = true;
    statusEl.style.color = '#8b949e';
    statusEl.textContent = '기기 사양(GPU/VRAM/RAM) 확인 중...';

    try {
      const engineEl = document.getElementById('cfg-local-engine');
      let engine = (engineEl && engineEl.value) || 'strata';
      let specs = await window.tabmind.checkLocalSpecs(engine);

      if (specs.fallbackEngine) {
        const switchToFallback = confirm(
          `⚠ ${specs.advisory}\n\n대신 호환되는 '${specs.fallbackEngine.toUpperCase()}' 엔진으로 자동 전환하여 사양을 다시 확인하고 구축할까요?`
        );
        if (switchToFallback) {
          engine = specs.fallbackEngine;
          if (engineEl) engineEl.value = engine;
          specs = await window.tabmind.checkLocalSpecs(engine);
        }
      }
      const vramText = specs.vramMb > 0 ? `${Math.round(specs.vramMb / 1024)}GB VRAM` : 'VRAM 미감지';
      const engineState = specs.hasEngine ? '설치됨' : '미설치 (자동 설치)';
      const summaryLines = [
        `엔진: ${specs.engine.toUpperCase()} (${engineState})`,
        `GPU: ${specs.gpuName} (${vramText}) | RAM: ${specs.ramGb}GB | CPU: ${specs.cpuCores}스레드`,
        `최적 디스크: ${specs.bestDrive || 'C:\\'} (여유 ${specs.freeDiskGb ?? 0}GB)`,
        `추천 모델: ${specs.recommendedModel}`,
        `자동 최적 옵션: ${specs.bestOptions}`,
      ];
      if (specs.advisory) summaryLines.push(`⚠ ${specs.advisory}`);
      const summary = summaryLines.join('\n');
      statusEl.textContent = summary;
      tab.messages.push({
        role: 'console',
        content: `🖥 콘솔 화면 (사양 체크)\n${summary}`,
      });
      renderMessages();
      persist();

      const ok = confirm(
        `${summary}\n\n이 사양과 최적 옵션으로 로컬 LLM(${specs.engine})을 구축하고 현재 탭의 Base URL과 Model ID에 자동 적용할까요?`
      );
      if (!ok) {
        statusEl.textContent = '로컬 LLM 구축이 취소되었습니다.';
        return;
      }

      statusEl.style.color = '#79c0ff';
      statusEl.textContent = `${specs.engine} 구축 및 모델(${specs.recommendedModel}) 다운로드 중... 잠시만 기다려주세요.`;

      const startedAt = Date.now();
      const progressMsg = {
        role: 'console',
        content: `🖥 콘솔 화면 (다운로드 진행 상태)\n⏳ ${specs.engine} 다운로드 및 구축 진행 중... (경과: 0초)`,
      };
      tab.messages.push(progressMsg);
      renderMessages();

      const progressTimer = setInterval(() => {
        const sec = Math.floor((Date.now() - startedAt) / 1000);
        progressMsg.content = `🖥 콘솔 화면 (다운로드 진행 상태)\n⏳ ${specs.engine} 다운로드 및 구축 진행 중... (경과: ${sec}초)`;
        if (tab.id === state.activeTabId) renderMessages();
      }, 5000);

      let res;
      try {
        const loraAdapter = (document.getElementById('cfg-lora-adapter')?.value || '').trim();
        res = await window.tabmind.setupLocalLlm(
          tab.id,
          specs.engine,
          specs.recommendedModel,
          specs.bestOptions,
          loraAdapter || null
        );
        const totalSec = Math.floor((Date.now() - startedAt) / 1000);
        progressMsg.content = `🖥 콘솔 화면 (다운로드 진행 상태)\nSUCCESS: ${specs.engine} 다운로드 및 구축 완료! (총 소요: ${totalSec}초)`;
      } finally {
        clearInterval(progressTimer);
      }

      tab.baseUrl = res.baseUrl;
      tab.model = res.model;
      tab.apiKey = res.apiKey || `local-${specs.engine}`;
      renderSettings();
      persist();

      statusEl.style.color = '#3fb950';
      statusEl.textContent = `구축 완료! [${res.engine}] ${res.baseUrl} / ${res.model}\n옵션: ${res.options}`;
    } catch (err) {
      statusEl.style.color = '#f85149';
      statusEl.textContent = `구축 실패: ${err}`;
    } finally {
      setupLocalLlmBtn.disabled = false;
    }
  });
}

// 로컬 LLM 구축 완료 여부 체크 및 원격 -> 로컬 설정 전환
const switchLocalLlmBtn = document.getElementById('switch-local-llm-btn');
if (switchLocalLlmBtn) {
  switchLocalLlmBtn.addEventListener('click', async () => {
    const tab = getActiveTab();
    const statusEl = document.getElementById('local-llm-status');
    if (!tab || !statusEl) return;

    const engineEl = document.getElementById('cfg-local-engine');
    const engine = (engineEl && engineEl.value) || 'strata';
    const localUrl = engine === 'ollama' ? 'http://127.0.0.1:11434/v1' : 'http://127.0.0.1:8080/v1';
    const localKey = engine === 'ollama' ? 'ollama' : `local-${engine}`;

    switchLocalLlmBtn.disabled = true;
    statusEl.style.color = '#8b949e';
    statusEl.textContent = `로컬 LLM(${engine}: ${localUrl}) 연결 확인 중...`;

    try {
      const res = await window.tabmind.testEndpoint({ baseUrl: localUrl, apiKey: localKey });
      if (res && res.ok) {
        const detectedModel = Array.isArray(res.models) && res.models.length > 0 ? res.models[0] : tab.model;
        tab.baseUrl = localUrl;
        tab.model = detectedModel;
        tab.apiKey = localKey;
        renderSettings();
        persist();

        const msg = `SUCCESS: 로컬 LLM(${engine}) 연결 확인 완료!\nBase URL: ${localUrl}\nModel ID: ${detectedModel}`;
        statusEl.style.color = '#3fb950';
        statusEl.textContent = `로컬 전환 완료! (${localUrl} / ${detectedModel})`;
        tab.messages.push({ role: 'console', content: `🖥 콘솔 화면 (로컬 LLM 전환)\n${msg}` });
        renderMessages();
        persist();
      } else {
        const errText = (res && res.error) || '연결 응답 없음';
        statusEl.style.color = '#f85149';
        statusEl.textContent = `로컬 LLM 미실행 (${localUrl}): ${errText}`;
        tab.messages.push({
          role: 'console',
          content: `🖥 콘솔 화면 (로컬 LLM 확인)\nERROR: 로컬 LLM(${engine})이 아직 실행 중이 아닙니다 (${localUrl}).\n상세: ${errText}`,
        });
        renderMessages();
        persist();
      }
    } catch (err) {
      statusEl.style.color = '#f85149';
      statusEl.textContent = `확인 오류: ${err}`;
    } finally {
      switchLocalLlmBtn.disabled = false;
    }
  });
}
