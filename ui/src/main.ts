import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { save } from "@tauri-apps/plugin-dialog";
import { escapeHtml, renderMarkdown } from "./markdown";

type Session = {
  id: number;
  title: string;
  domain: string;
  start_url: string;
  created_at: string;
  updated_at: string;
  last_audit_status?: string | null;
  last_audit_at?: string | null;
  open_findings: number;
};

type MessageRecord = {
  id: number;
  session_id: number;
  role: string;
  content: string;
  tool_calls?: string | null;
  tool_call_id?: string | null;
  tool_name?: string | null;
  reasoning?: string | null;
  created_at: string;
};

type Finding = {
  id: number;
  session_id: number;
  fingerprint: string;
  check_id: string;
  category: string;
  title: string;
  description: string;
  target: string;
  evidence: unknown;
  recommendation: string;
  priority: string;
  assignees: string[];
  confidence: string;
  status: string;
  first_audit_id?: number | null;
  last_audit_id?: number | null;
  run_status?: string | null;
};

type DocumentRow = {
  id: number;
  session_id: number;
  audit_id?: number | null;
  kind: string;
  format: string;
  title: string;
  path: string;
  created_at: string;
};

type SkillItem = {
  id: number;
  name: string;
  description: string;
  tags: string;
  enabled: boolean;
  source: string;
  priority: number;
};

type ModelInfo = { id: string; context_window?: number | null };

type SettingsView = {
  endpoint: string;
  api_key: string;
  model: string;
  context_window: number;
  context_window_explicit: boolean;
  compression_percent: number;
  sample_per_template: number;
  scrapling_path?: string | null;
  browser_path?: string | null;
  default_pdf_dir?: string | null;
  browser_available: boolean;
  scrapling_available: boolean;
  scrapling_resolved?: string | null;
  skills_count: number;
};

type AuditEvent = {
  audit_id: number;
  session_id: number;
  status: string;
  stage: string;
  message: string;
  found: number;
  checked: number;
  templates: number;
  current_url?: string | null;
  error?: string | null;
  summary?: Record<string, unknown> | null;
};

type DeltaPayload = { session_id: number; task_id: number; delta: string };
type ToolPayload = { session_id: number; task_id: number; name: string; status: string; detail?: string | null };
type DonePayload = { session_id: number; task_id: number; message_id?: number | null; error?: string | null };
type StartedPayload = { session_id: number; task_id: number };

const STATE = {
  session: null as Session | null,
  sessions: [] as Session[],
  settings: null as SettingsView | null,
  skills: [] as SkillItem[],
  auditRunning: false,
  currentAuditId: null as number | null,
  currentTaskId: null as number | null,
  chatBusy: false,
  streamText: "",
  activeTab: "chat",
};

const PRIORITY_LABEL: Record<string, string> = {
  blocker: "Блокер",
  important: "Важно",
  nice_to_have: "Желательно",
};

const ROLE_LABEL: Record<string, string> = {
  programmer: "Программист",
  copywriter: "Копирайтер",
  content_manager: "Контент-менеджер",
  marketer: "Маркетолог",
  owner: "Владелец",
};

const RUN_STATUS_LABEL: Record<string, string> = {
  new: "новое",
  still_open: "осталось",
  fixed: "исправлено",
  regressed: "регресс",
  ignored: "исключено",
};

const AUDIT_STATUS_LABEL: Record<string, string> = {
  running: "идёт",
  complete: "готов",
  aborted: "прерван",
  failed: "ошибка",
};

const STAGE_LABEL: Record<string, string> = {
  availability: "Проверка доступности",
  robots: "robots.txt",
  sitemap: "sitemap.xml",
  discover: "Обнаружение URL",
  crawl: "Обход выборки",
  analyze: "Анализ",
  findings: "Находки",
  report: "PDF-отчёт",
  done: "Готово",
  error: "Ошибка",
};

function el<T extends HTMLElement = HTMLElement>(id: string): T {
  const node = document.getElementById(id);
  if (!node) {
    throw new Error(`нет элемента #${id}`);
  }
  return node as T;
}

function setHidden(node: HTMLElement, hidden: boolean): void {
  node.hidden = hidden;
}

let toastTimer: number | undefined;
function toast(text: string, kind: "info" | "error" = "info"): void {
  const node = el("toast");
  node.textContent = text;
  node.className = `toast ${kind}`;
  node.hidden = false;
  if (toastTimer) window.clearTimeout(toastTimer);
  toastTimer = window.setTimeout(() => {
    node.hidden = true;
  }, 4200);
}

function errorText(error: unknown): string {
  if (typeof error === "string") return error;
  if (error && typeof error === "object" && "message" in error) {
    return String((error as { message: unknown }).message);
  }
  return String(error);
}

function formatDate(value?: string | null): string {
  if (!value) return "";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleString("ru-RU", { day: "2-digit", month: "2-digit", year: "2-digit", hour: "2-digit", minute: "2-digit" });
}

// --- вкладки ---

function switchTab(tab: string): void {
  STATE.activeTab = tab;
  document.querySelectorAll<HTMLButtonElement>(".tab").forEach((button) => {
    button.classList.toggle("active", button.dataset.tab === tab);
  });
  document.querySelectorAll<HTMLElement>(".tab-panel").forEach((panel) => {
    panel.classList.toggle("active", panel.id === `tab-${tab}`);
  });
  if (tab === "problems") void loadFindings();
  if (tab === "documents") void loadDocuments();
  if (tab === "settings") void loadSettingsTab();
}

// --- события бэкенда ---

async function listenEvents(): Promise<void> {
  await listen<StartedPayload>("chat-started", (event) => {
    STATE.currentTaskId = event.payload.task_id;
    setChatBusy(true);
    el("chat-status").textContent = "Агент работает…";
  });
  await listen<DeltaPayload>("chat-delta", (event) => {
    if (!STATE.session || event.payload.session_id !== STATE.session.id) return;
    STATE.currentTaskId = event.payload.task_id;
    STATE.streamText += event.payload.delta;
    const bubble = el("stream-bubble");
    bubble.hidden = false;
    bubble.innerHTML = renderMarkdown(STATE.streamText);
    scrollMessages();
  });
  await listen<ToolPayload>("chat-tool", (event) => {
    if (!STATE.session || event.payload.session_id !== STATE.session.id) return;
    STATE.currentTaskId = event.payload.task_id;
    const activity = el("activity");
    activity.hidden = false;
    const statusLabel = event.payload.status === "started" ? "выполняется" : event.payload.status === "error" ? "ошибка" : "готово";
    const detail = event.payload.detail ? ` · ${event.payload.detail}` : "";
    activity.textContent = `Инструмент: ${event.payload.name} — ${statusLabel}${detail}`;
  });
  await listen<DonePayload>("chat-done", (event) => {
    if (!STATE.session || event.payload.session_id !== STATE.session.id) return;
    STATE.currentTaskId = event.payload.task_id;
    setChatBusy(false);
    el("stream-bubble").hidden = true;
    STATE.streamText = "";
    if (event.payload.error) {
      el("activity").hidden = false;
      el("activity").textContent = `Остановлено: ${event.payload.error}`;
      toast(event.payload.error, "error");
    } else {
      el("activity").hidden = true;
    }
    void loadMessages();
    void loadSessions();
    void refreshCounters();
  });
  await listen<AuditEvent>("audit-event", (event) => {
    const payload = event.payload;
    const panel = el("audit-panel");
    if (payload.status === "running") {
      STATE.auditRunning = true;
      STATE.currentAuditId = payload.audit_id;
      panel.hidden = false;
      el("audit-stage").textContent = STAGE_LABEL[payload.stage] || payload.stage;
      el("audit-message").textContent = payload.message;
      el("audit-counters").textContent = `Найдено URL: ${payload.found} · проверено: ${payload.checked} · шаблонов: ${payload.templates}`;
      el("audit-current-url").textContent = payload.current_url || "";
      const percent = payload.found > 0 ? Math.min(100, Math.round((payload.checked / payload.found) * 100)) : 8;
      el("audit-progress-bar").style.width = `${Math.max(percent, 4)}%`;
      if (STATE.session && payload.session_id === STATE.session.id) {
        setChatBusy(true);
      }
    } else {
      STATE.auditRunning = false;
      STATE.currentAuditId = null;
      el("audit-progress-bar").style.width = payload.status === "complete" ? "100%" : "0%";
      if (payload.status === "complete") {
        const s = payload.summary || {};
        toast(`Аудит завершён: проблем ${s.total ?? "?"}, блокеров ${s.blocker ?? 0}`);
        el("audit-stage").textContent = "Аудит завершён";
        el("audit-message").textContent = "PDF-отчёт сформирован";
        window.setTimeout(() => {
          if (!STATE.auditRunning) panel.hidden = true;
        }, 6000);
      } else {
        toast(`Аудит ${payload.status === "aborted" ? "прерван" : "завершился с ошибкой"}: ${payload.error || payload.message}`, "error");
        panel.hidden = true;
      }
      void loadSessions();
      void refreshCounters();
      if (STATE.session && payload.session_id === STATE.session.id) {
        void loadMessages();
      }
    }
  });
}

function scrollMessages(): void {
  const box = el("messages");
  box.scrollTop = box.scrollHeight;
}

// --- сессии ---

async function loadSessions(): Promise<void> {
  try {
    STATE.sessions = await invoke<Session[]>("sessions_list");
  } catch (error) {
    toast(errorText(error), "error");
    return;
  }
  if (STATE.session) {
    const fresh = STATE.sessions.find((item) => item.id === STATE.session!.id);
    if (fresh) STATE.session = fresh;
  }
  renderSessions();
  updateHeader();
}

function renderSessions(): void {
  const list = el<HTMLUListElement>("session-list");
  const query = el<HTMLInputElement>("session-search").value.trim().toLowerCase();
  list.replaceChildren();
  const filtered = STATE.sessions.filter((session) => {
    if (!query) return true;
    return session.title.toLowerCase().includes(query) || session.domain.toLowerCase().includes(query);
  });
  if (filtered.length === 0) {
    const empty = document.createElement("li");
    empty.className = "session-empty";
    empty.textContent = query ? "Ничего не найдено" : "Сессий пока нет. Нажмите «Новая сессия».";
    list.append(empty);
    return;
  }
  for (const session of filtered) {
    const item = document.createElement("li");
    item.className = `session-item${STATE.session?.id === session.id ? " active" : ""}`;
    const main = document.createElement("button");
    main.type = "button";
    main.className = "session-main";
    main.innerHTML = `<strong>${escapeHtml(session.title || session.domain)}</strong>
      <span class="session-meta">${escapeHtml(formatDate(session.last_audit_at || session.updated_at))}</span>`;
    main.addEventListener("click", () => {
      void selectSession(session);
    });
    const badges = document.createElement("div");
    badges.className = "session-badges";
    if (session.last_audit_status) {
      const status = document.createElement("span");
      status.className = `badge status-${session.last_audit_status}`;
      status.textContent = AUDIT_STATUS_LABEL[session.last_audit_status] || session.last_audit_status;
      badges.append(status);
    }
    if (session.open_findings > 0) {
      const count = document.createElement("span");
      count.className = "badge";
      count.textContent = String(session.open_findings);
      badges.append(count);
    }
    const del = document.createElement("button");
    del.type = "button";
    del.className = "session-delete";
    del.title = "Удалить сессию";
    del.textContent = "×";
    del.addEventListener("click", (event) => {
      event.stopPropagation();
      void deleteSession(session);
    });
    item.append(main, badges, del);
    list.append(item);
  }
}

async function deleteSession(session: Session): Promise<void> {
  if (!window.confirm(`Удалить сессию «${session.title}» со всеми аудитами, находками и PDF?`)) return;
  try {
    await invoke("session_delete", { sessionId: session.id });
    if (STATE.session?.id === session.id) {
      STATE.session = null;
      el("messages").replaceChildren();
      el("problems-list").replaceChildren();
      el("documents-list").replaceChildren();
    }
    await loadSessions();
    if (!STATE.session && STATE.sessions.length > 0) {
      await selectSession(STATE.sessions[0]);
    }
  } catch (error) {
    toast(errorText(error), "error");
  }
}

async function selectSession(session: Session): Promise<void> {
  STATE.session = session;
  STATE.currentAuditId = null;
  STATE.currentTaskId = null;
  STATE.streamText = "";
  el("stream-bubble").hidden = true;
  el("activity").hidden = true;
  renderSessions();
  updateHeader();
  await loadMessages();
  await refreshCounters();
  if (STATE.activeTab === "problems") await loadFindings();
  if (STATE.activeTab === "documents") await loadDocuments();
  updateChatControls();
}

function updateHeader(): void {
  el("current-domain").textContent = STATE.session ? STATE.session.title || STATE.session.domain : "Выберите сессию";
  el("current-url").textContent = STATE.session?.start_url || "";
  el("model-badge").textContent = STATE.settings?.model ? `Модель: ${STATE.settings.model}` : "";
}

function updateChatControls(): void {
  const enabled = Boolean(STATE.session) && Boolean(STATE.settings?.model) && !STATE.chatBusy;
  el<HTMLButtonElement>("chat-send").disabled = !enabled;
  el<HTMLTextAreaElement>("chat-input").disabled = !STATE.session || !STATE.settings?.model;
}

function setChatBusy(busy: boolean): void {
  STATE.chatBusy = busy;
  el("chat-stop").hidden = !busy;
  el("chat-status").textContent = busy ? "Агент работает…" : "";
  updateChatControls();
}

// --- сообщения ---

async function loadMessages(): Promise<void> {
  if (!STATE.session) return;
  const sessionId = STATE.session.id;
  let messages: MessageRecord[] = [];
  try {
    messages = await invoke<MessageRecord[]>("session_messages", { sessionId });
  } catch (error) {
    toast(errorText(error), "error");
    return;
  }
  if (!STATE.session || STATE.session.id !== sessionId) return;
  const box = el("messages");
  box.replaceChildren();
  for (const message of messages) {
    if (message.role === "tool") continue;
    if (message.role === "assistant" && !message.content.trim()) continue;
    const bubble = document.createElement("div");
    bubble.className = `message ${message.role === "user" ? "user" : "assistant"}`;
    if (message.role === "assistant") {
      bubble.innerHTML = renderMarkdown(message.content);
    } else {
      bubble.textContent = message.content;
    }
    box.append(bubble);
  }
  if (messages.length === 0) {
    const hint = document.createElement("div");
    hint.className = "chat-hint";
    hint.textContent = "Напишите агенту или создайте новую сессию со ссылкой на сайт.";
    box.append(hint);
  }
  scrollMessages();
}

async function sendMessage(text: string): Promise<void> {
  const clean = text.trim();
  if (!clean || !STATE.session || STATE.chatBusy) return;
  const box = el("messages");
  const userBubble = document.createElement("div");
  userBubble.className = "message user";
  userBubble.textContent = clean;
  box.append(userBubble);
  scrollMessages();
  STATE.streamText = "";
  el("stream-bubble").hidden = true;
  el("stream-bubble").innerHTML = "";
  setChatBusy(true);
  try {
    await invoke("chat_send", { sessionId: STATE.session.id, message: clean });
    await loadSessions();
  } catch (error) {
    const message = errorText(error);
    toast(message, "error");
    el("activity").hidden = false;
    el("activity").textContent = `Ошибка: ${message}`;
  } finally {
    setChatBusy(false);
    el("stream-bubble").hidden = true;
    STATE.streamText = "";
    await loadMessages();
    await refreshCounters();
  }
}

// --- находки и документы ---

async function refreshCounters(): Promise<void> {
  if (!STATE.session) {
    el("problems-count").textContent = "0";
    el("documents-count").textContent = "0";
    return;
  }
  try {
    const findings = await invoke<Finding[]>("findings_list", { sessionId: STATE.session.id, status: null });
    el("problems-count").textContent = String(findings.filter((f) => f.status === "open").length);
  } catch {
    /* счётчик — не критично */
  }
  try {
    const documents = await invoke<DocumentRow[]>("documents_list", { sessionId: STATE.session.id });
    el("documents-count").textContent = String(documents.length);
  } catch {
    /* счётчик — не критично */
  }
}

async function loadFindings(): Promise<void> {
  if (!STATE.session) {
    el("problems-list").replaceChildren();
    return;
  }
  const status = el<HTMLSelectElement>("problems-status").value || null;
  let findings: Finding[] = [];
  try {
    findings = await invoke<Finding[]>("findings_list", { sessionId: STATE.session.id, status });
  } catch (error) {
    toast(errorText(error), "error");
    return;
  }
  const list = el("problems-list");
  list.replaceChildren();
  if (findings.length === 0) {
    const empty = document.createElement("p");
    empty.className = "hint";
    empty.textContent = "Находок нет. Запустите аудит в чате: «Сделай SEO-аудит сайта».";
    list.append(empty);
    return;
  }
  for (const finding of findings) {
    const details = document.createElement("details");
    details.className = `finding priority-${finding.priority}`;
    const summary = document.createElement("summary");
    const roleLabels = finding.assignees.map((role) => ROLE_LABEL[role] || role).join(", ");
    summary.innerHTML = `<span class="finding-title">${escapeHtml(finding.title)}</span>
      <span class="badges">
        <span class="badge ${finding.priority}">${escapeHtml(PRIORITY_LABEL[finding.priority] || finding.priority)}</span>
        ${finding.run_status ? `<span class="badge">${escapeHtml(RUN_STATUS_LABEL[finding.run_status] || finding.run_status)}</span>` : ""}
        ${finding.status !== "open" ? `<span class="badge">${finding.status === "fixed" ? "исправлено" : "исключено"}</span>` : ""}
      </span>`;
    details.append(summary);
    const body = document.createElement("div");
    body.className = "finding-body";
    body.innerHTML = `
      <p class="hint">Кому: ${escapeHtml(roleLabels || "—")} · Цель: <code>${escapeHtml(finding.target)}</code> · Уверенность: ${finding.confidence === "hypothesis" ? "гипотеза" : "подтверждено"}</p>
      <p>${escapeHtml(finding.description)}</p>
      <div class="label">Рекомендация</div>
      <p>${escapeHtml(finding.recommendation)}</p>
      <div class="label">Доказательство</div>
      <pre>${escapeHtml(JSON.stringify(finding.evidence, null, 2).slice(0, 3000))}</pre>
      <div class="row gap finding-actions"></div>`;
    const actions = body.querySelector<HTMLDivElement>(".finding-actions")!;
    const addAction = (label: string, status: string, cls = "secondary") => {
      const button = document.createElement("button");
      button.type = "button";
      button.className = `btn ${cls} small`;
      button.textContent = label;
      button.addEventListener("click", async () => {
        try {
          await invoke("finding_set_status", { id: finding.id, status });
          await loadFindings();
          await refreshCounters();
          await loadSessions();
        } catch (error) {
          toast(errorText(error), "error");
        }
      });
      actions.append(button);
    };
    if (finding.status !== "fixed") addAction("Отметить исправленной", "fixed");
    if (finding.status !== "ignored") addAction("Исключить", "ignored");
    if (finding.status !== "open") addAction("Вернуть в работу", "open");
    details.append(body);
    list.append(details);
  }
}

async function loadDocuments(): Promise<void> {
  if (!STATE.session) {
    el("documents-list").replaceChildren();
    return;
  }
  let docs: DocumentRow[] = [];
  try {
    docs = await invoke<DocumentRow[]>("documents_list", { sessionId: STATE.session.id });
  } catch (error) {
    toast(errorText(error), "error");
    return;
  }
  const list = el("documents-list");
  list.replaceChildren();
  if (docs.length === 0) {
    const empty = document.createElement("p");
    empty.className = "hint";
    empty.textContent = "Документов пока нет. PDF появится после завершения аудита.";
    list.append(empty);
    return;
  }
  for (const doc of docs) {
    const card = document.createElement("div");
    card.className = "doc-card";
    const filename = doc.path.split("/").pop() || doc.path;
    card.innerHTML = `<div><strong>${escapeHtml(doc.title)}</strong>
      <div class="hint">${escapeHtml(doc.format.toUpperCase())} · ${escapeHtml(formatDate(doc.created_at))} · ${escapeHtml(filename)}</div>
      <div class="hint mono path-line">${escapeHtml(doc.path)}</div></div>`;
    const actions = document.createElement("div");
    actions.className = "row gap";
    const choose = document.createElement("button");
    choose.type = "button";
    choose.className = "btn primary small";
    choose.textContent = "Сохранить как…";
    choose.addEventListener("click", async () => {
      try {
        let target: string | null = null;
        try {
          target = await save({ defaultPath: filename });
        } catch {
          target = null;
        }
        if (target === null) {
          return;
        }
        const result = await invoke<{ saved_to: string }>("document_save_as", { documentId: doc.id, target });
        toast(`Сохранено: ${result.saved_to}`);
      } catch (error) {
        toast(errorText(error), "error");
      }
    });
    const desktop = document.createElement("button");
    desktop.type = "button";
    desktop.className = "btn secondary small";
    desktop.textContent = "На рабочий стол";
    desktop.addEventListener("click", async () => {
      try {
        const result = await invoke<{ saved_to: string }>("document_save_as", { documentId: doc.id, target: null });
        toast(`Сохранено: ${result.saved_to}`);
      } catch (error) {
        toast(errorText(error), "error");
      }
    });
    actions.append(choose, desktop);
    card.append(actions);
    list.append(card);
  }
}

// --- настройки ---

function fillModelSelect(select: HTMLSelectElement, models: ModelInfo[], preferred?: string): void {
  select.replaceChildren();
  for (const model of models) {
    const option = document.createElement("option");
    option.value = model.id;
    option.textContent = model.context_window ? `${model.id} (${model.context_window} токенов)` : model.id;
    option.dataset.context = model.context_window ? String(model.context_window) : "";
    select.append(option);
  }
  if (preferred && models.some((model) => model.id === preferred)) {
    select.value = preferred;
  } else if (models.length > 0) {
    select.value = models[0].id;
  }
}

async function onboardingLoadModels(): Promise<void> {
  const endpoint = el<HTMLInputElement>("ob-endpoint").value.trim();
  const key = el<HTMLInputElement>("ob-key").value;
  const status = el("ob-models-status");
  if (!endpoint) {
    status.textContent = "Укажите endpoint.";
    return;
  }
  status.textContent = "Загружаем модели…";
  try {
    const models = await invoke<ModelInfo[]>("models_list", { endpoint, apiKey: key });
    if (models.length === 0) {
      status.textContent = "Провайдер не вернул список — введите модель вручную.";
      el("ob-model-row").hidden = true;
      el("ob-model-manual-row").hidden = false;
      return;
    }
    el("ob-model-row").hidden = false;
    el("ob-model-manual-row").hidden = true;
    fillModelSelect(el<HTMLSelectElement>("ob-model"), models);
    status.textContent = `Найдено моделей: ${models.length}`;
    applyContextFromSelect("ob-model", "ob-context");
  } catch (error) {
    status.textContent = errorText(error);
    el("ob-model-row").hidden = true;
    el("ob-model-manual-row").hidden = false;
  }
}

function applyContextFromSelect(selectId: string, contextInputId: string): void {
  const select = el<HTMLSelectElement>(selectId);
  const option = select.selectedOptions[0];
  if (!option) return;
  const context = Number(option.dataset.context || "");
  if (context > 0) {
    el<HTMLInputElement>(contextInputId).value = String(context);
  }
}

async function onboardingSubmit(event: Event): Promise<void> {
  event.preventDefault();
  const errorBox = el("ob-error");
  errorBox.hidden = true;
  const endpoint = el<HTMLInputElement>("ob-endpoint").value.trim();
  const apiKey = el<HTMLInputElement>("ob-key").value;
  const manualModel = el<HTMLInputElement>("ob-model-manual").value.trim();
  const model = el("ob-model-row").hidden ? manualModel : el<HTMLSelectElement>("ob-model").value || manualModel;
  const contextWindow = Number(el<HTMLInputElement>("ob-context").value) || 240000;
  if (!endpoint || !model) {
    errorBox.textContent = "Укажите API endpoint и модель.";
    errorBox.hidden = false;
    return;
  }
  try {
    await invoke("settings_save", {
      input: {
        endpoint,
        api_key: apiKey,
        model,
        context_window: contextWindow,
        sample_per_template: 3,
      },
    });
    await bootMain();
  } catch (error) {
    errorBox.textContent = errorText(error);
    errorBox.hidden = false;
  }
}

async function loadSettingsTab(): Promise<void> {
  try {
    STATE.settings = await invoke<SettingsView>("settings_get");
  } catch (error) {
    toast(errorText(error), "error");
    return;
  }
  const s = STATE.settings;
  el<HTMLInputElement>("set-endpoint").value = s.endpoint || "";
  el<HTMLInputElement>("set-key").value = s.api_key || "";
  el<HTMLInputElement>("set-context").value = String(s.context_window || 240000);
  el<HTMLInputElement>("set-sample").value = String(s.sample_per_template || 3);
  el<HTMLInputElement>("set-scrapling").value = s.scrapling_path || "";
  el<HTMLInputElement>("set-pdf-dir").value = s.default_pdf_dir || "";
  el<HTMLInputElement>("set-model-manual").value = s.model || "";
  const select = el<HTMLSelectElement>("set-model");
  select.replaceChildren();
  const option = document.createElement("option");
  option.value = s.model;
  option.textContent = s.model || "—";
  select.append(option);
  el("pdf-default-dir").textContent = s.default_pdf_dir ? `PDF по умолчанию: ${s.default_pdf_dir}` : "PDF по умолчанию: Рабочий стол";
  el("skills-count").textContent = `${s.skills_count}`;
  await loadSkillsList();
  await loadWorkspaceFacts();
}

async function settingsLoadModels(): Promise<void> {
  const endpoint = el<HTMLInputElement>("set-endpoint").value.trim();
  const key = el<HTMLInputElement>("set-key").value;
  const status = el("set-models-status");
  if (!endpoint) {
    status.textContent = "Укажите endpoint";
    return;
  }
  status.textContent = "Загружаем…";
  try {
    const models = await invoke<ModelInfo[]>("models_list", { endpoint, apiKey: key });
    if (models.length === 0) {
      status.textContent = "Список пуст — введите модель вручную";
      return;
    }
    fillModelSelect(el<HTMLSelectElement>("set-model"), models, el<HTMLInputElement>("set-model-manual").value || STATE.settings?.model);
    el<HTMLInputElement>("set-model-manual").value = el<HTMLSelectElement>("set-model").value;
    status.textContent = `Найдено: ${models.length}`;
    applyContextFromSelect("set-model", "set-context");
  } catch (error) {
    status.textContent = errorText(error);
  }
}

async function settingsSubmit(event: Event): Promise<void> {
  event.preventDefault();
  const errorBox = el("set-error");
  errorBox.hidden = true;
  const endpoint = el<HTMLInputElement>("set-endpoint").value.trim();
  const apiKey = el<HTMLInputElement>("set-key").value;
  const selectModel = el<HTMLSelectElement>("set-model").value;
  const manualModel = el<HTMLInputElement>("set-model-manual").value.trim();
  const model = manualModel || selectModel;
  const contextWindow = Number(el<HTMLInputElement>("set-context").value) || 240000;
  const sample = Number(el<HTMLInputElement>("set-sample").value) || 3;
  const scraplingPath = el<HTMLInputElement>("set-scrapling").value.trim();
  const pdfDir = el<HTMLInputElement>("set-pdf-dir").value.trim();
  try {
    STATE.settings = await invoke<SettingsView>("settings_save", {
      input: {
        endpoint,
        api_key: apiKey,
        model,
        context_window: contextWindow,
        sample_per_template: sample,
        scrapling_path: scraplingPath,
        default_pdf_dir: pdfDir,
      },
    });
    toast("Настройки сохранены");
    updateHeader();
    await loadWorkspaceFacts();
  } catch (error) {
    errorBox.textContent = errorText(error);
    errorBox.hidden = false;
  }
}

async function checkComponents(): Promise<void> {
  const box = el("components-report");
  box.hidden = false;
  box.textContent = "Проверяем компоненты…";
  try {
    const report = await invoke<Record<string, unknown>>("components_check");
    box.textContent = JSON.stringify(report, null, 2);
    if (report.scrapling_ok) toast("Компоненты готовы");
    else if (!report.scrapling_ok) toast("Scrapling MCP не отвечает — проверьте путь", "error");
  } catch (error) {
    box.textContent = errorText(error);
  }
}

async function loadWorkspaceFacts(): Promise<void> {
  try {
    const status = await invoke<Record<string, unknown>>("workspace_status");
    const dl = el("workspace-facts");
    dl.replaceChildren();
    const rows: Array<[string, string]> = [
      ["Рабочая область", String(status.path ?? "")],
      ["База", String(status.db_path ?? "")],
      ["Схема", `v${status.schema_version ?? "?"}`],
      ["Скиллы", String(status.skills_count ?? 0)],
      ["Chromium", status.browser_available ? "доступен" : "не найден"],
      ["Scrapling MCP", status.scrapling_available ? "найден" : "не найден"],
    ];
    for (const [label, value] of rows) {
      const dt = document.createElement("dt");
      dt.textContent = label;
      const dd = document.createElement("dd");
      dd.textContent = value;
      dl.append(dt, dd);
    }
  } catch (error) {
    toast(errorText(error), "error");
  }
}

async function loadSkillsList(): Promise<void> {
  try {
    STATE.skills = await invoke<SkillItem[]>("skills_list");
  } catch (error) {
    toast(errorText(error), "error");
    return;
  }
  renderSkills();
}

function renderSkills(): void {
  const query = el<HTMLInputElement>("skills-search").value.trim().toLowerCase();
  const list = el("skills-list");
  list.replaceChildren();
  const filtered = STATE.skills.filter((skill) => {
    if (!query) return true;
    return (
      skill.name.toLowerCase().includes(query) ||
      skill.description.toLowerCase().includes(query) ||
      skill.tags.toLowerCase().includes(query)
    );
  });
  const label = document.createElement("div");
  label.className = "hint";
  label.textContent = `Показано ${filtered.length} из ${STATE.skills.length}`;
  list.append(label);
  for (const skill of filtered.slice(0, 500)) {
    const row = document.createElement("label");
    row.className = "skill-row";
    const checkbox = document.createElement("input");
    checkbox.type = "checkbox";
    checkbox.checked = skill.enabled;
    checkbox.addEventListener("change", async () => {
      try {
        await invoke("skill_set_enabled", { id: skill.id, enabled: checkbox.checked });
        skill.enabled = checkbox.checked;
      } catch (error) {
        checkbox.checked = !checkbox.checked;
        toast(errorText(error), "error");
      }
    });
    const text = document.createElement("div");
    text.innerHTML = `<strong>${escapeHtml(skill.name)}</strong><div class="hint">${escapeHtml(skill.description.slice(0, 220))}</div>`;
    row.append(checkbox, text);
    list.append(row);
  }
}

async function addSkillSubmit(event: Event): Promise<void> {
  event.preventDefault();
  const name = el<HTMLInputElement>("add-skill-name").value.trim();
  const content = el<HTMLTextAreaElement>("add-skill-content").value;
  if (!name || !content.trim()) {
    toast("Укажите имя и содержимое скилла", "error");
    return;
  }
  try {
    await invoke("skill_save_command", { name, content });
    el<HTMLInputElement>("add-skill-name").value = "";
    el<HTMLTextAreaElement>("add-skill-content").value = "";
    toast("Скилл сохранён");
    await loadSettingsTab();
  } catch (error) {
    toast(errorText(error), "error");
  }
}

// --- запуск ---

function bindUi(): void {
  document.querySelectorAll<HTMLButtonElement>(".tab").forEach((button) => {
    button.addEventListener("click", () => switchTab(button.dataset.tab || "chat"));
  });

  el("ob-load-models").addEventListener("click", () => void onboardingLoadModels());
  el("onboarding-form").addEventListener("submit", (event) => void onboardingSubmit(event));
  el<HTMLSelectElement>("ob-model").addEventListener("change", () => applyContextFromSelect("ob-model", "ob-context"));

  el("btn-new-session").addEventListener("click", () => {
    const form = el("new-session-form");
    form.hidden = !form.hidden;
    if (!form.hidden) el<HTMLInputElement>("new-session-url").focus();
  });
  el("new-session-cancel").addEventListener("click", () => {
    el("new-session-form").hidden = true;
  });
  el("new-session-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    const url = el<HTMLInputElement>("new-session-url").value.trim();
    if (!url) return;
    if (!window.confirm("Аудит большого сайта может идти долго. Не закрывайте окно и не усыпляйте компьютер до завершения. Начать?")) {
      return;
    }
    try {
      const session = await invoke<Session>("session_create", { url });
      el<HTMLInputElement>("new-session-url").value = "";
      el("new-session-form").hidden = true;
      await loadSessions();
      await selectSession(session);
      await sendMessage(`Сделай полный SEO-аудит сайта ${session.start_url}. Сначала вызови инструмент audit_start.`);
    } catch (error) {
      toast(errorText(error), "error");
    }
  });
  el("session-search").addEventListener("input", () => renderSessions());

  el("chat-form").addEventListener("submit", (event) => {
    event.preventDefault();
    const input = el<HTMLTextAreaElement>("chat-input");
    const text = input.value;
    if (!text.trim()) return;
    input.value = "";
    void sendMessage(text);
  });
  el<HTMLTextAreaElement>("chat-input").addEventListener("keydown", (event) => {
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      el("chat-form").dispatchEvent(new Event("submit", { cancelable: true }));
    }
  });
  el("chat-stop").addEventListener("click", async () => {
    try {
      if (STATE.currentAuditId) await invoke("audit_cancel", { auditId: STATE.currentAuditId });
      if (STATE.currentTaskId) await invoke("chat_cancel", { taskId: STATE.currentTaskId });
    } catch (error) {
      toast(errorText(error), "error");
    }
  });
  el("audit-stop").addEventListener("click", async () => {
    if (!STATE.currentAuditId) return;
    try {
      await invoke("audit_cancel", { auditId: STATE.currentAuditId });
    } catch (error) {
      toast(errorText(error), "error");
    }
  });

  el("problems-status").addEventListener("change", () => void loadFindings());
  el("problems-refresh").addEventListener("click", () => void loadFindings());
  el("problems-pdf").addEventListener("click", () => {
    if (!STATE.session) return;
    switchTab("chat");
    void sendMessage("Сформируй PDF-отчёт по последнему аудиту в этой сессии.");
  });
  el("documents-refresh").addEventListener("click", () => void loadDocuments());

  el("set-load-models").addEventListener("click", () => void settingsLoadModels());
  el("settings-form").addEventListener("submit", (event) => void settingsSubmit(event));
  el<HTMLSelectElement>("set-model").addEventListener("change", () => {
    el<HTMLInputElement>("set-model-manual").value = el<HTMLSelectElement>("set-model").value;
    applyContextFromSelect("set-model", "set-context");
  });
  el("set-check").addEventListener("click", () => void checkComponents());
  el("refresh-status").addEventListener("click", () => void loadWorkspaceFacts());
  el("skills-search").addEventListener("input", () => renderSkills());
  el("add-skill-form").addEventListener("submit", (event) => void addSkillSubmit(event));
}

async function showOnboarding(): Promise<void> {
  el("onboarding").hidden = false;
  el("main").hidden = true;
  try {
    const settings = await invoke<SettingsView>("settings_get");
    el<HTMLInputElement>("ob-endpoint").value = settings.endpoint || "";
    el<HTMLInputElement>("ob-key").value = settings.api_key || "";
    el<HTMLInputElement>("ob-context").value = String(settings.context_window || 240000);
    if (settings.model) el<HTMLInputElement>("ob-model-manual").value = settings.model;
    if (settings.endpoint) {
      await onboardingLoadModels();
    }
  } catch {
    /* пустая форма */
  }
}

async function bootMain(): Promise<void> {
  el("onboarding").hidden = true;
  el("main").hidden = false;
  await loadSettingsView();
  await loadSessions();
  await loadWorkspaceFacts();
  if (STATE.sessions.length > 0 && !STATE.session) {
    await selectSession(STATE.sessions[0]);
  }
  updateChatControls();
}

async function loadSettingsView(): Promise<void> {
  try {
    STATE.settings = await invoke<SettingsView>("settings_get");
  } catch (error) {
    toast(errorText(error), "error");
  }
  updateHeader();
  updateChatControls();
}

async function boot(): Promise<void> {
  await listenEvents();
  bindUi();
  try {
    const status = await invoke<Record<string, unknown>>("workspace_status");
    const sidebar = el("sidebar-status");
    sidebar.textContent = status.model_configured ? `База: v${status.schema_version} · скиллов: ${status.skills_count}` : "Модель не подключена";
    if (!status.model_configured) {
      await showOnboarding();
    } else {
      await bootMain();
    }
  } catch (error) {
    toast(`Ошибка запуска: ${errorText(error)}`, "error");
  }
}

void boot();
