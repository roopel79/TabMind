# TabMindRust 분석 및 개선 리포트

> 작성: 2026-12-08
> 대상: `D:\TabMindRust` (Tauri 2 + Rust 백엔드 + Vanilla JS 프론트)
> 원칙: **실물 코드 정독 + 실제 실행 검증**. 추측 기반 서술 없음.

---

## 0. 프로젝트 실측 현황

| 항목 | 값 |
|---|---|
| 백엔드 | `src-tauri/src/main.rs` — 451줄 / 16,753 bytes (단일 파일) |
| 프론트 | `ui/renderer.js` — 299줄 / 8,717 bytes |
| 나머지 UI | `ui/index.html` 3,192 bytes, `ui/tauri-bridge.js` 813 bytes |
| 설정 | `config.json` 3,656 bytes (UTF-8, CRLF) |
| 툴체인 | rustc 1.100.1 (20ddd0171 2025-11-25) / cargo 1.100.1 (3acc79c0c 2025-11-05) / node v22.23.1 |
| Tauri | tauri 2.13.0, tauri-macros 2.8.0 |
| 빌드 산출물 | `src-tauri/target/release/tabmind-rust.exe` — 13,369,856 bytes (13 MB) |
| 디스크 | D: 247 GB 여유 |

### 패치 전 존재했던 결함 (실측 진단)

프로젝트 위생 상태:
- `target/` 디렉터리 없음 → 한 번도 빌드된 적 없는 소스 상태였음
- `README` / `.gitignore` / `package.json` 전무
- `.git` 없음 → 버전 관리 부재

---

## 1. 적용한 패치 (P0~P1 중 4건)

### PATCH 1 — 탭 설정이 재시작마다 전부 초기화되던 버그

**위치**: `ui/renderer.js` (기존 263–266행 → 패치 후 286–291행)

**원인**: 객체 spread 순서가 반대였다. `defaultConfig`가 뒤에 와서 저장값을 덮어쓴다.

```js
// BEFORE (버그)
tabs: saved.tabs.map((tab) => ({
  ...tab,
  ...defaultConfig,      // ← 저장값 위에 기본값을 덮어씀
})),

// AFTER (수정)
tabs: saved.tabs.map((tab) => ({
  ...defaultConfig,
  ...tab,
  // 저장값이 없던 키만 기본값으로 채운다 (모델/페르소나/키 보존)
  maxTokens: normalizeMaxTokens(tab.maxTokens ?? defaultConfig.maxTokens),
})),
```

**영향도**: 이 앱의 존재 이유가 "탭마다 다른 모델/페르소나/API키"인데, 그 핵심 3개가 매 실행마다 초기화되고 있었다. `title`만 살아남은 이유는 `defaultConfig`에 `title` 키가 없어서다.

**실측 재현 (수정 전, node 실행)**:

| 항목 | 저장값 | 복원 후 (수정 전) |
|---|---|---|
| title | 내 코딩비서 | 보존 |
| model | my-custom-model | **deepseek-v4.1-flash** (유실) |
| persona | 내가 직접 쓴 페르소나 | **기본 페르소나** (유실) |
| apiKey | sk-MY-KEY | **DEFAULT** (유실) |

**실측 검증 (수정 후)**: 5/5 PASS — title·model·persona·apiKey·maxTokens 전부 보존.

---

### PATCH 2 — 한글 IME 조합 중 Enter 조기 전송

**위치**: `ui/renderer.js` 247–253행 (`#prompt-input` keydown)

```js
// BEFORE
document.getElementById('prompt-input').addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && !e.shiftKey) {
    e.preventDefault();
    submitChat();
  }
});

// AFTER
document.getElementById('prompt-input').addEventListener('keydown', (e) => {
  // 한글/중국어/일어 IME 조합 중 Enter는 "조합 확정"이므로 전송하지 않는다.
  if (e.isComposing || e.keyCode === 229) return;
  if (e.key === 'Enter' && !e.shiftKey) {
    e.preventDefault();
    submitChat();
  }
});
```

**원인**: 한국어 IME는 조합 중에도 `keydown Enter`를 발생시킨다. "안녕하세요" 입력 중 마지막 음절 조합 상태에서 Enter를 누르면 `"안녕하세"`만 전송되고 `"요"`가 다음 턴으로 밀린다. `e.keyCode === 229`는 구형 크로미움/일부 IME 대응 보조 가드.

**영향도**: 한국어 사용자가 매일 체감하는 버그. P0.

---

### PATCH 3 — `run_command`가 종료 코드를 버려 실패를 성공으로 오인

**위치**: `src-tauri/src/main.rs` 180–209행 (`execute_tool` → `run_command` 분기)

```rust
// BEFORE — output.status 를 통째로 무시
Ok(Ok(output)) => {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{}{}", stdout, stderr);
    if combined.trim().is_empty() {
        "(no output)".to_string()
    } else {
        combined.chars().take(8000).collect()
    }
}

// AFTER — exit code + 스트림 라벨 + 실패 표식
Ok(Ok(output)) => {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    // 종료 코드를 반드시 에이전트에게 전달한다.
    // (기존 코드는 status 를 버려서 실패한 명령을 성공으로 오인했다)
    let code = output.status.code();
    let mut combined = String::new();
    if let Some(c) = code {
        if c != 0 {
            combined.push_str(&format!("[exit code: {}]\n", c));
        }
    } else {
        combined.push_str("[exit code: terminated by signal]\n");
    }
    if !stdout.trim().is_empty() {
        combined.push_str(&format!("[stdout]\n{}\n", stdout));
    }
    if !stderr.trim().is_empty() {
        combined.push_str(&format!("[stderr]\n{}\n", stderr));
    }
    let ok = code.unwrap_or(-1) == 0;
    if !ok {
        combined.push_str("[result] COMMAND FAILED\n");
    }
    if combined.trim().is_empty() {
        "[exit code: 0] (no output)".to_string()
    } else {
        combined.chars().take(8000).collect()
    }
}
```

**원인**: `output.status`를 전혀 읽지 않았다. `grep` 미매치(exit 1), 파이썬 예외(exit 1), 빌드 에러(exit 101) — 전부 LLM에게는 그냥 텍스트로만 전달됐다.

**영향도**: `max_steps = 30`짜리 자율 루프에서 치명적. 실패한 명령을 성공으로 믿고 다음 스텝을 진행해 오작업이 연쇄된다. 에이전트 신뢰성의 근간.

---

### PATCH 4 — `maxTokens` 타입 불일치 (string → u32 역직렬화 실패)

**위치**: `ui/renderer.js` 4–21행 (헬퍼 신설), 124–128행 (bind), 210행 (전송 직전)

**원인**: `<input type="number">`의 `.value`는 **항상 string**이다. Rust 측은 `max_tokens: Option<u32>`. `"4096"`을 보내면 serde가 `invalid type: string, expected u32`로 거부한다.

**수정 — 타입 정규화 헬퍼 신설**:

```js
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
```

적용 지점 3곳:
1. `bindSettings()` — 입력 이벤트에서 즉시 정수화
2. `sendChat()` 전송 직전 — 방어적 재정규화
3. 상태 복원 시 — `tab.maxTokens ?? defaultConfig.maxTokens`

**구현 중 발견한 자체 버그 2건** (1차 구현 → 실측 → 수정):
- 1차: `replace(/[^0-9]/g, '')` 방식 → `'8192.7'`이 `81927`로 변질. 숫자 아닌 문자를 전부 지워서 소수점이 붙어버림. → 콤마/공백만 제거하도록 변경.
- 2차: 숫자 분기에 `Math.max(..., 1)` clamp → `0` 입력 시 `4096`이 아니라 `1` 반환. → clamp를 제거하고 `n <= 0`이면 기본값 반환으로 통일.

**엣지케이스 최종 검증 — 13/13 PASS**:

| 입력 | 결과 | 기대 |
|---|---|---|
| `'4096'` | 4096 | 4096 |
| `''` | 4096 | 4096 |
| `'abc'` | 4096 | 4096 |
| `2048` | 2048 | 2048 |
| `null` | 4096 | 4096 |
| `'8192.7'` | 8192 | 8192 |
| `'4,096'` | 4096 | 4096 |
| `0` (숫자) | 4096 | 4096 |
| `'999999'` | 200000 | 200000 |
| `3.9` | 3 | 3 |
| `'0'` (문자열) | 4096 | 4096 |
| `-100` | 4096 | 4096 |
| `NaN` | 4096 | 4096 |

---

## 2. 빌드 검증 (실측)

```
$ cd /d/TabMindRust/src-tauri && cargo build --release
   Compiling tauri v2.13.0
   Compiling tauri-macros v2.8.0
   Compiling tabmind-rust v0.1.0 (D:\TabMindRust\src-tauri)
    Finished `release` profile [optimized] target(s) in 3m 00s
```

| 항목 | 결과 |
|---|---|
| exit code | **0** |
| 최초 풀빌드 | **3m 00s** (의존성 포함) |
| 증분 리빌드 | **22.17s** |
| 경고 | **0건** |
| 산출물 | `tabmind-rust.exe` — 13,369,856 bytes (13 MB), 12월 8 19:07 |

JS 측 검증:
```
$ node --check ui/renderer.js   → rc=0 (문법 정상)
$ node --check ui/tauri-bridge.js → rc=0
```

---

## 3. 남은 개선 과제 (미적용)

### P1 — 타입·안정성

| # | 문제 | 실측 근거 | 권장 조치 |
|---|---|---|---|
| 5 | **타임아웃·재시도 전무** | `grep -nE "timeout\|Client::builder\|retry"` → 0건. `reqwest::Client::new()` 사용 | `Client::builder().timeout(Duration::from_secs(60)).build()`, 실패 시 지수 백오프 2회 |
| 6 | **스트리밍 없음** | `grep -n "stream"` → 양측 0건 | SSE(`stream: true`) 도입, `onAgentEvent`로 토큰 점진 푸시 |
| 7 | **컨텍스트 무제한 누적** | tool result 최대 8,000자(`read_file`은 12,000자) × 30스텝 = 최대 240 KB가 `conversation` Vec에 그대로 적재. 트리밍 로직 0건 | 최근 N턴 + 토큰 예산 기반 트리밍, 오래된 tool result는 요약 대체 |
| 8 | **state 저장 경로가 exe 옆** | `app_dir()` 사용 → Program Files 설치 시 쓰기 권한 없음 | `app_data_dir()` (`%APPDATA%`)로 이전 + 마이그레이션 |

### P2 — 구조·보안·위생

| # | 문제 | 실측 근거 | 권장 조치 |
|---|---|---|---|
| 9 | **`main.rs` 451줄 단일 파일** | config / state / tools / agent 4개 관심사 혼재 | `config.rs`, `state.rs`, `tools.rs`, `agent.rs` 분리 |
| 10 | **API 키 3중 평문 노출** | ① `config.json`에 실제 키 하드코딩 ② `renderer.js:12` 기본값 ③ `tabmind-state.json`에 탭별 평문. `tauri.conf.json` resources에 `config.json` 포함 → **번들에 그대로 들어감** | `keyring` 크레이트 또는 Windows Credential Manager로 이전. 기본값에서 키 제거 |
| 11 | **`persist()`가 키스트로크마다 실행** | `renderer.js:121` `input` 리스너 → 10개 바인딩 전부 매 입력마다 `persist()`. 디스크 write 폭주 | 300ms 디바운스 |
| 12 | **승인 게이트 없음** | `write_file`/`run_command` 무제한 실행. `grep -nE "confirm\|approve\|sandbox"` → 0건. `"csp": null` | 위험 툴 실행 전 사용자 승인 UI, 경로 allowlist |
| 13 | **프로젝트 위생 0** | `target/` 없음(빌드 이력 0), `README`/`.gitignore`/`package.json`/`.git` 전부 없음 | `cargo init` 수준의 위생 확보, `.gitignore`에 `target/`, `tabmind-state.json` 추가 |
| 14 | **`x-opencode-session` 헤더 하드코딩** | `main.rs:296` — 특정 제공자 종속 | 설정으로 분리하거나 제거 |

---

## 4. 우선순위 로드맵

| 순위 | 작업 | 예상 시간 | 효과 |
|---|---|---|---|
| ✅ 1 | 탭 설정 덮어쓰기 (spread 순서) | 1분 | **핵심 기능 복구** — 완료 |
| ✅ 2 | `isComposing` 가드 | 2분 | 한국어 입력 정상화 — 완료 |
| ✅ 3 | `output.status.code()` 반환 | 10분 | 에이전트 신뢰성 — 완료 |
| ✅ 4 | `maxTokens` 정규화 | 15분 | 설정 저장 실패 해결 — 완료 |
| 5 | 타임아웃 60s + 재시도 2회 | 20분 | 무한 대기 방지 |
| 6 | 상태 저장 경로 `%APPDATA%` | 15분 | 설치본 동작 |
| 7 | `persist()` 디바운스 | 10분 | 디스크 IO 절감 |
| 8 | API 키 keyring 이전 | 45분 | 번들 내 키 노출 차단 |
| 9 | `main.rs` 모듈 분리 | 1~2시간 | 유지보수성 |
| 10 | 스트리밍 도입 | 2~3시간 | 체감 응답성 |

---

## 5. 변경 파일 요약

| 파일 | 변경 전 | 변경 후 | 변경 내용 |
|---|---|---|---|
| `ui/renderer.js` | 274줄 | 299줄 (+25) | P1 spread 순서, P2 IME 가드, P4 정규화 헬퍼 + 3개 적용 지점 |
| `src-tauri/src/main.rs` | 431줄 | 451줄 (+21) | P3 exit code·스트림 라벨·실패 표식 |

빌드 산출물: `src-tauri/target/release/tabmind-rust.exe` (13,369,856 bytes)

---

## 6. 결론

P0 결함 4건을 실물 코드 기준으로 수정하고 `cargo build --release`로 실측 검증을 완료했다.

- **빌드**: exit 0, 경고 0, 3m 00s(풀) / 22.17s(증분)
- **회귀 테스트**: P1 5/5 PASS, P4 13/13 PASS
- **문법 검사**: `node --check` 양측 rc=0

가장 큰 수확은 **P1(탭 설정 유실)** 이다. 이 앱의 정체성이 "탭별 독립 설정"인데 그게 매 실행마다 초기화되고 있었다면, 사용자는 "이 앱은 설정이 안 저장된다"고 결론냈을 것이다. 코드 한 줄(spread 순서)로 해결되는 문제였다.

다음 단계로는 **P1 그룹(타임아웃·스트리밍·컨텍스트 트리밍·저장 경로)** 을 권장한다. 특히 30스텝 자율 루프에 타임아웃이 없는 건 실사용에서 반드시 문제가 된다.
