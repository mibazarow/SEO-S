import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open, save } from "@tauri-apps/plugin-dialog";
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
  attachments?: DocumentRow[];
  created_at: string;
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

type AuditRow = {
  id: number;
  session_id: number;
  status: string;
  started_at: string;
  finished_at?: string | null;
  coverage?: Record<string, unknown> | null;
  summary?: Record<string, unknown> | null;
  error?: string | null;
};

type FindingItem = {
  id: number;
  check_id: string;
  category: string;
  title: string;
  description: string;
  target: string;
  recommendation: string;
  priority: string;
  assignees: string[];
  confidence: string;
  status: string;
  run_status?: string | null;
  updated_at: string;
};

type ModelInfo = { id: string; context_window?: number | null };

type SelectOption = { value: string; label: string; context?: number | null };

type ModelSelectControl = {
  setOptions(models: ModelInfo[], preferred?: string): void;
  setSingle(value: string): void;
  getValue(): string;
  getContext(): number | null;
  setDisabled(disabled: boolean): void;
  onChange(handler: (value: string) => void): void;
};

const SELECTS = new Map<string, ModelSelectControl>();
const SELECT_CLOSERS: Array<{ root: HTMLElement; close: () => void }> = [];

type SectionPreview = {
  path: string;
  count: number;
  excludable: boolean;
};

type SiteStructure = {
  url: string;
  domain: string;
  total_urls: number;
  sitemap_found: boolean;
  sections: SectionPreview[];
  warnings: string[];
};

let pendingStructure: (SiteStructure & { inputUrl: string }) | null = null;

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
  busySessions: new Set<number>(),
  sessionTasks: new Map<number, number>(),
  uploading: false,
  streamText: "",
  pendingAttachments: [] as DocumentRow[],
  findingsAudits: [] as AuditRow[],
  findingsAuditId: null as number | null,
  findingsItems: [] as FindingItem[],
  findingsFilter: "all",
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

function isSessionBusy(sessionId: number | null | undefined): boolean {
  return sessionId != null && STATE.busySessions.has(sessionId);
}

function isCurrentBusy(): boolean {
  return isSessionBusy(STATE.session?.id);
}

function createSelect(rootId: string): ModelSelectControl {
  const root = el(rootId);
  const labelledBy = root.getAttribute("aria-labelledby");
  root.classList.add("select");
  root.replaceChildren();

  const trigger = document.createElement("button");
  trigger.type = "button";
  trigger.className = "select-trigger";
  trigger.setAttribute("role", "combobox");
  trigger.setAttribute("aria-haspopup", "listbox");
  trigger.setAttribute("aria-expanded", "false");
  const menuId = `${rootId}-listbox`;
  trigger.setAttribute("aria-controls", menuId);
  if (labelledBy) trigger.setAttribute("aria-labelledby", labelledBy);

  const valueSpan = document.createElement("span");
  valueSpan.className = "select-value";
  const chevron = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  chevron.setAttribute("viewBox", "0 0 16 16");
  chevron.setAttribute("aria-hidden", "true");
  chevron.classList.add("select-chevron");
  const chevronPath = document.createElementNS("http://www.w3.org/2000/svg", "path");
  chevronPath.setAttribute("d", "m4 6 4 4 4-4");
  chevron.append(chevronPath);
  trigger.append(valueSpan, chevron);

  const menu = document.createElement("ul");
  menu.className = "select-menu";
  menu.id = menuId;
  menu.setAttribute("role", "listbox");
  menu.hidden = true;
  root.append(trigger, menu);

  let options: SelectOption[] = [];
  let value = "";
  let activeIndex = -1;
  let open = false;
  let disabled = false;
  let typeBuffer = "";
  let typeTimer: number | undefined;
  const handlers: Array<(value: string) => void> = [];

  const selectedOption = () => options.find((option) => option.value === value);

  const updateValueText = () => {
    const option = selectedOption();
    valueSpan.textContent = option ? option.label : "Модель не выбрана";
    trigger.title = option ? option.label : "";
  };

  const renderMenu = () => {
    menu.replaceChildren();
    if (options.length === 0) {
      const empty = document.createElement("li");
      empty.className = "select-empty";
      empty.textContent = "Нет вариантов";
      menu.append(empty);
      return;
    }
    options.forEach((option, index) => {
      const item = document.createElement("li");
      item.className = `select-option${index === activeIndex ? " is-active" : ""}`;
      item.id = `${rootId}-option-${index}`;
      item.setAttribute("role", "option");
      item.setAttribute("aria-selected", option.value === value ? "true" : "false");
      const label = document.createElement("span");
      label.textContent = option.label;
      item.append(label);
      if (option.context) {
        const meta = document.createElement("span");
        meta.className = "select-option-meta";
        meta.textContent = `${option.context} токенов`;
        item.append(meta);
      }
      item.addEventListener("pointerdown", (event) => event.preventDefault());
      item.addEventListener("click", () => selectOption(index, true));
      menu.append(item);
    });
  };

  const scrollActive = () => {
    if (activeIndex < 0) return;
    document.getElementById(`${rootId}-option-${activeIndex}`)?.scrollIntoView({ block: "nearest" });
  };

  const updateActive = () => {
    trigger.setAttribute(
      "aria-activedescendant",
      open && activeIndex >= 0 ? `${rootId}-option-${activeIndex}` : "",
    );
    menu.querySelectorAll<HTMLElement>(".select-option").forEach((node, index) => {
      node.classList.toggle("is-active", index === activeIndex);
    });
  };

  const closeMenu = (focusTrigger = false) => {
    if (!open) return;
    open = false;
    menu.hidden = true;
    trigger.setAttribute("aria-expanded", "false");
    trigger.removeAttribute("aria-activedescendant");
    if (focusTrigger) trigger.focus();
  };

  const openMenu = () => {
    if (disabled || open) return;
    for (const entry of SELECT_CLOSERS) {
      if (entry.root !== root) entry.close();
    }
    open = true;
    activeIndex = Math.max(
      0,
      options.findIndex((option) => option.value === value),
    );
    renderMenu();
    updateActive();
    menu.hidden = false;
    trigger.setAttribute("aria-expanded", "true");
    scrollActive();
  };

  function selectOption(index: number, notify: boolean): void {
    const option = options[index];
    if (!option) return;
    const changed = option.value !== value;
    value = option.value;
    activeIndex = index;
    updateValueText();
    closeMenu(true);
    if (changed && notify) {
      for (const handler of handlers) handler(value);
    }
  }

  const move = (delta: number) => {
    if (options.length === 0) return;
    if (!open) {
      openMenu();
      return;
    }
    activeIndex = (activeIndex + delta + options.length) % options.length;
    updateActive();
    scrollActive();
  };

  trigger.addEventListener("click", () => {
    if (open) closeMenu();
    else openMenu();
  });

  trigger.addEventListener("keydown", (event) => {
    switch (event.key) {
      case "ArrowDown":
        event.preventDefault();
        move(1);
        break;
      case "ArrowUp":
        event.preventDefault();
        move(-1);
        break;
      case "Home":
        if (open) {
          event.preventDefault();
          activeIndex = 0;
          updateActive();
          scrollActive();
        }
        break;
      case "End":
        if (open) {
          event.preventDefault();
          activeIndex = options.length - 1;
          updateActive();
          scrollActive();
        }
        break;
      case "Enter":
      case " ":
        if (open) {
          event.preventDefault();
          selectOption(activeIndex, true);
        } else if (event.key === " ") {
          event.preventDefault();
          openMenu();
        }
        break;
      case "Escape":
        if (open) {
          event.preventDefault();
          closeMenu(true);
        }
        break;
      case "Tab":
        closeMenu();
        break;
      default:
        if (event.key.length === 1 && !event.metaKey && !event.ctrlKey && !event.altKey) {
          typeBuffer += event.key.toLowerCase();
          if (typeTimer) window.clearTimeout(typeTimer);
          typeTimer = window.setTimeout(() => {
            typeBuffer = "";
          }, 500);
          const index = options.findIndex((option) => option.label.toLowerCase().startsWith(typeBuffer));
          if (index >= 0) {
            if (!open) openMenu();
            activeIndex = index;
            updateActive();
            scrollActive();
          }
        }
    }
  });

  document.addEventListener("pointerdown", (event) => {
    if (!root.contains(event.target as Node)) closeMenu();
  });

  const api: ModelSelectControl = {
    setOptions(models, preferred) {
      options = models.map((model) => ({
        value: model.id,
        label: model.id,
        context: model.context_window ?? null,
      }));
      if (preferred && options.some((option) => option.value === preferred)) {
        value = preferred;
      } else if (!options.some((option) => option.value === value)) {
        value = options[0]?.value ?? "";
      }
      updateValueText();
      if (open) {
        activeIndex = Math.max(
          0,
          options.findIndex((option) => option.value === value),
        );
        renderMenu();
        updateActive();
      }
    },
    setSingle(nextValue) {
      options = [{ value: nextValue, label: nextValue || "Модель не выбрана", context: null }];
      value = nextValue;
      updateValueText();
      if (open) {
        activeIndex = 0;
        renderMenu();
        updateActive();
      }
    },
    getValue: () => value,
    getContext: () => selectedOption()?.context ?? null,
    setDisabled(nextDisabled) {
      disabled = nextDisabled;
      trigger.disabled = nextDisabled;
      if (nextDisabled) closeMenu();
    },
    onChange(handler) {
      handlers.push(handler);
    },
  };

  SELECTS.set(rootId, api);
  SELECT_CLOSERS.push({ root, close: () => closeMenu() });
  updateValueText();
  return api;
}

function selectControl(id: string): ModelSelectControl {
  const control = SELECTS.get(id);
  if (!control) {
    throw new Error(`список #${id} не инициализирован`);
  }
  return control;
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
  document.querySelectorAll<HTMLButtonElement>(".tab").forEach((button) => {
    button.classList.toggle("active", button.dataset.tab === tab);
  });
  document.querySelectorAll<HTMLElement>(".tab-panel").forEach((panel) => {
    panel.classList.toggle("active", panel.id === `tab-${tab}`);
  });
  if (tab === "settings") void loadSettingsTab();
  if (tab === "findings") void loadFindingsTab();
}

// --- события бэкенда ---

async function listenEvents(): Promise<void> {
  await listen<StartedPayload>("chat-started", (event) => {
    const sessionId = event.payload.session_id;
    STATE.sessionTasks.set(sessionId, event.payload.task_id);
    setChatBusy(true, sessionId);
    if (STATE.session?.id === sessionId) {
      STATE.currentTaskId = event.payload.task_id;
      el("chat-status").textContent = "Агент работает…";
    }
  });
  await listen<DeltaPayload>("chat-delta", (event) => {
    if (!STATE.session || event.payload.session_id !== STATE.session.id) return;
    STATE.currentTaskId = event.payload.task_id;
    STATE.streamText += event.payload.delta;
    const stick = isNearBottom(el("messages"));
    const bubble = el("stream-bubble");
    bubble.hidden = false;
    bubble.innerHTML = renderMarkdown(STATE.streamText);
    if (stick) scrollMessages();
  });
  await listen<ToolPayload>("chat-tool", (event) => {
    if (!STATE.session || event.payload.session_id !== STATE.session.id) return;
    STATE.currentTaskId = event.payload.task_id;
    const activity = el("activity");
    activity.hidden = false;
    const statusLabel = event.payload.status === "started" ? "выполняется" : event.payload.status === "error" ? "ошибка" : "готово";
    const detail = event.payload.detail ? ` (${event.payload.detail})` : "";
    activity.textContent = `Инструмент ${event.payload.name}: ${statusLabel}${detail}`;
  });
  await listen<DonePayload>("chat-done", (event) => {
    const sessionId = event.payload.session_id;
    STATE.sessionTasks.delete(sessionId);
    setChatBusy(false, sessionId);
    if (STATE.session && sessionId === STATE.session.id) {
      void loadSessions();
      if (document.getElementById("tab-findings")?.classList.contains("active")) {
        void loadFindingsTab();
      }
    }
    if (!STATE.session || sessionId !== STATE.session.id) return;
    STATE.currentTaskId = event.payload.task_id;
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
  });
  await listen<AuditEvent>("audit-event", (event) => {
    const payload = event.payload;
    if (!STATE.session || payload.session_id !== STATE.session.id) return;
    const panel = el("audit-panel");
    if (payload.status === "running") {
      STATE.auditRunning = true;
      STATE.currentAuditId = payload.audit_id;
      panel.hidden = false;
      el("audit-stage").textContent = STAGE_LABEL[payload.stage] || payload.stage;
      el("audit-message").textContent = payload.message;
      el("audit-counters").textContent = `Найдено URL: ${payload.found}, проверено: ${payload.checked}, шаблонов: ${payload.templates}`;
      el("audit-current-url").textContent = payload.current_url || "";
      const percent = payload.found > 0 ? Math.min(100, Math.round((payload.checked / payload.found) * 100)) : 8;
      el("audit-progress-bar").style.width = `${Math.max(percent, 4)}%`;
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
      if (STATE.session && payload.session_id === STATE.session.id) {
        void loadMessages();
      }
    }
  });
}

function isNearBottom(box: HTMLElement): boolean {
  return box.scrollHeight - box.scrollTop - box.clientHeight < 120;
}

function scrollMessages(): void {
  const box = el("messages");
  box.scrollTop = box.scrollHeight;
}

function clearMessages(): void {
  const box = el("messages-inner");
  const stream = el("stream-bubble");
  for (const child of Array.from(box.children)) {
    if (child !== stream) child.remove();
  }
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
    main.setAttribute("aria-current", STATE.session?.id === session.id ? "true" : "false");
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
    del.setAttribute("aria-label", `Удалить сессию ${session.title || session.domain}`);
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
    const taskId = STATE.sessionTasks.get(session.id);
    if (taskId) {
      try {
        await invoke("chat_cancel", { taskId });
      } catch {
        /* задача уже завершилась */
      }
      STATE.sessionTasks.delete(session.id);
    }
    if (STATE.session?.id === session.id && STATE.currentAuditId) {
      try {
        await invoke("audit_cancel", { auditId: STATE.currentAuditId });
      } catch {
        /* аудит уже завершился */
      }
    }
    STATE.busySessions.delete(session.id);
    await invoke("session_delete", { sessionId: session.id });
    if (STATE.session?.id === session.id) {
      STATE.session = null;
      STATE.currentTaskId = null;
      STATE.currentAuditId = null;
      STATE.pendingAttachments = [];
      clearMessages();
      el("stream-bubble").hidden = true;
      el("activity").hidden = true;
      el("audit-panel").hidden = true;
      renderPendingAttachments();
      updateChatControls();
    }
    await loadSessions();
    if (!STATE.session && STATE.sessions.length > 0) {
      await selectSession(STATE.sessions[0]);
    } else if (!STATE.session) {
      updateEmptyState();
      updateChatControls();
    }
  } catch (error) {
    toast(errorText(error), "error");
  }
}

async function selectSession(session: Session): Promise<void> {
  STATE.session = session;
  STATE.currentAuditId = null;
  STATE.currentTaskId = STATE.sessionTasks.get(session.id) ?? null;
  STATE.streamText = "";
  STATE.pendingAttachments = [];
  el("stream-bubble").hidden = true;
  el("activity").hidden = true;
  el("audit-panel").hidden = true;
  renderSessions();
  renderPendingAttachments();
  updateHeader();
  updateEmptyState();
  await loadMessages();
  updateChatControls();
}

function updateHeader(): void {
  el("current-domain").textContent = STATE.session ? STATE.session.title || STATE.session.domain : "Выберите сессию";
  el("current-url").textContent = STATE.session?.start_url || "";
  el("model-badge").textContent = STATE.settings?.model ? `Модель: ${STATE.settings.model}` : "";
}

function updateEmptyState(): void {
  const hasSession = Boolean(STATE.session);
  el("chat-empty").hidden = hasSession;
  el("messages").hidden = !hasSession;
  el("chat-form").hidden = !hasSession;
  el("stream-bubble").hidden = !hasSession || !STATE.streamText;
  if (!hasSession) el("activity").hidden = true;
}

function openNewSessionForm(): void {
  switchTab("chat");
  const form = el("new-session-form");
  form.hidden = false;
  form.classList.remove("attention");
  void form.offsetWidth;
  form.classList.add("attention");
  el("new-session-status").hidden = true;
  const input = el<HTMLInputElement>("new-session-url");
  input.focus();
  input.select();
  window.setTimeout(() => form.classList.remove("attention"), 1800);
}

function updateStructureSummary(): void {
  if (!pendingStructure) return;
  const checks = Array.from(
    el("structure-list").querySelectorAll<HTMLInputElement>('input[type="checkbox"]'),
  );
  const included = checks.filter((item) => item.checked);
  const urls = included.reduce((sum, item) => sum + Number(item.dataset.count || 0), 0);
  const excluded = checks.length - included.length;
  let text = `К обходу: разделов ${included.length} из ${checks.length}, URL ${urls}`;
  if (excluded > 0) text += ` · исключено разделов: ${excluded}`;
  el("structure-summary").textContent = text;
}

function openStructureModal(structure: SiteStructure & { inputUrl: string }): void {
  pendingStructure = structure;
  el("structure-url").textContent = structure.url;
  const list = el("structure-list");
  list.replaceChildren();
  for (const section of structure.sections) {
    const row = document.createElement("label");
    row.className = "structure-row";
    const check = document.createElement("input");
    check.type = "checkbox";
    check.checked = true;
    check.dataset.path = section.path;
    check.dataset.count = String(section.count);
    if (!section.excludable) {
      check.disabled = true;
      row.classList.add("structure-row-root");
    }
    check.addEventListener("change", updateStructureSummary);
    const name = document.createElement("span");
    name.className = "structure-name";
    const path = document.createElement("span");
    path.className = "structure-path";
    path.textContent = section.path;
    name.append(path);
    if (!section.excludable) {
      const note = document.createElement("span");
      note.className = "structure-root-note";
      note.textContent = "главная, всегда включается";
      name.append(note);
    }
    const meta = document.createElement("span");
    meta.className = "structure-meta";
    meta.textContent = `${section.count} URL`;
    row.append(check, name, meta);
    list.append(row);
  }
  updateStructureSummary();
  const note = el("structure-note");
  if (!structure.sitemap_found) {
    note.textContent =
      "Sitemap не найден или пуст. Структура собрана по меню главной. Аудит может идти долго: не закрывайте окно до завершения.";
  } else {
    note.textContent = "Аудит может идти долго. Не закрывайте окно до завершения.";
  }
  el("main").inert = true;
  el("structure-modal").hidden = false;
  el("structure-start").focus();
}

function closeStructureModal(keepInput = true): void {
  el("structure-modal").hidden = true;
  el("main").inert = false;
  pendingStructure = null;
  if (keepInput) {
    const input = el<HTMLInputElement>("new-session-url");
    if (!input.value.trim()) input.focus();
  }
}

function selectedExcludedSections(): string[] {
  return Array.from(
    el("structure-list").querySelectorAll<HTMLInputElement>('input[type="checkbox"]'),
  )
    .filter((item) => !item.checked && !item.disabled)
    .map((item) => item.dataset.path || "")
    .filter(Boolean);
}

function updateChatControls(): void {
  const hasModel = Boolean(STATE.settings?.model);
  const canUseChat = Boolean(STATE.session) && hasModel;
  const currentBusy = isCurrentBusy();
  const busy = currentBusy || STATE.uploading;
  el("chat-stop").hidden = !currentBusy;
  el<HTMLButtonElement>("chat-send").disabled = !canUseChat || busy;
  el<HTMLButtonElement>("chat-attach").disabled = !canUseChat || busy;
  el<HTMLTextAreaElement>("chat-input").disabled = !canUseChat;
  if (STATE.uploading) {
    el("chat-status").textContent = "Загружаем документ…";
  } else if (currentBusy) {
    el("chat-status").textContent = "Агент работает…";
  } else {
    el("chat-status").textContent = "";
  }
}

function setChatBusy(busy: boolean, sessionId: number | null = STATE.session?.id ?? null): void {
  if (sessionId != null) {
    if (busy) STATE.busySessions.add(sessionId);
    else STATE.busySessions.delete(sessionId);
  }
  if (sessionId == null || STATE.session?.id === sessionId) {
    updateChatControls();
  }
}

// --- сообщения и документы в чате ---

function documentFilename(doc: DocumentRow): string {
  return doc.path.split(/[\\/]/).pop() || `${doc.title}.${doc.format}` || "document";
}

async function saveDocument(doc: DocumentRow, chooseTarget: boolean): Promise<void> {
  try {
    let target: string | null = null;
    if (chooseTarget) {
      try {
        target = await save({ defaultPath: documentFilename(doc) });
      } catch {
        target = null;
      }
      if (target === null) return;
    }
    const result = await invoke<{ saved_to: string }>("document_save_as", { documentId: doc.id, target });
    toast(`Сохранено: ${result.saved_to}`);
  } catch (error) {
    toast(errorText(error), "error");
  }
}

function documentCard(doc: DocumentRow): HTMLElement {
  const card = document.createElement("div");
  card.className = "chat-doc";
  const ext = document.createElement("span");
  ext.className = "chat-doc-ext";
  ext.textContent = (doc.format || "file").toUpperCase().slice(0, 5);
  const info = document.createElement("div");
  info.className = "chat-doc-info";
  const title = document.createElement("strong");
  title.textContent = doc.title;
  const meta = document.createElement("span");
  meta.className = "hint";
  meta.textContent = `${(doc.format || "file").toUpperCase()} · ${formatDate(doc.created_at)}`;
  info.append(title, meta);
  const actions = document.createElement("div");
  actions.className = "chat-doc-actions";
  const choose = document.createElement("button");
  choose.type = "button";
  choose.className = "btn primary small";
  choose.textContent = "Сохранить как…";
  choose.addEventListener("click", () => void saveDocument(doc, true));
  const desktop = document.createElement("button");
  desktop.type = "button";
  desktop.className = "btn secondary small";
  desktop.textContent = "На рабочий стол";
  desktop.addEventListener("click", () => void saveDocument(doc, false));
  actions.append(choose, desktop);
  card.append(ext, info, actions);
  return card;
}

function appendAttachments(bubble: HTMLElement, attachments?: DocumentRow[]): void {
  if (!attachments || attachments.length === 0) return;
  const box = document.createElement("div");
  box.className = "message-attachments";
  for (const doc of attachments) box.append(documentCard(doc));
  bubble.append(box);
}

function messageBubble(content: string, role: "user" | "assistant", attachments?: DocumentRow[]): HTMLElement {
  const bubble = document.createElement("div");
  bubble.className = `message ${role}`;
  if (role === "assistant") {
    bubble.innerHTML = renderMarkdown(content);
  } else {
    const text = document.createElement("div");
    text.className = "message-text";
    text.textContent = content;
    bubble.append(text);
  }
  appendAttachments(bubble, attachments);
  return bubble;
}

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
  const box = el("messages-inner");
  const stream = el("stream-bubble");
  clearMessages();
  let shown = 0;
  for (const message of messages) {
    if (message.role === "tool") continue;
    const attachments = message.attachments || [];
    if (message.role === "assistant" && !message.content.trim() && attachments.length === 0) continue;
    box.insertBefore(
      messageBubble(message.content, message.role === "user" ? "user" : "assistant", attachments),
      stream,
    );
    shown += 1;
  }
  if (shown === 0) {
    const hint = document.createElement("div");
    hint.className = "chat-hint";
    hint.textContent = "Напишите агенту вопрос по сайту или прикрепите готовый документ.";
    box.insertBefore(hint, stream);
  }
  scrollMessages();
}

function renderPendingAttachments(): void {
  const box = el("chat-attachments");
  box.replaceChildren();
  box.hidden = STATE.pendingAttachments.length === 0;
  for (const doc of STATE.pendingAttachments) {
    const chip = document.createElement("div");
    chip.className = "attachment-chip";
    const label = document.createElement("span");
    label.textContent = `${doc.title} · ${doc.format.toUpperCase()}`;
    const remove = document.createElement("button");
    remove.type = "button";
    remove.className = "attachment-remove";
    remove.title = "Убрать вложение";
    remove.textContent = "×";
    remove.addEventListener("click", () => {
      STATE.pendingAttachments = STATE.pendingAttachments.filter((item) => item.id !== doc.id);
      renderPendingAttachments();
      updateChatControls();
    });
    chip.append(label, remove);
    box.append(chip);
  }
}

async function attachFiles(): Promise<void> {
  if (!STATE.session || isCurrentBusy() || STATE.uploading) return;
  let selected: string | string[] | null = null;
  try {
    const result = await open({ multiple: true, directory: false, title: "Прикрепить документ" });
    selected = Array.isArray(result) ? result : result ? [result] : null;
  } catch (error) {
    toast(errorText(error), "error");
    return;
  }
  if (!selected || selected.length === 0) return;
  const sessionId = STATE.session.id;
  STATE.uploading = true;
  updateChatControls();
  try {
    for (const path of selected) {
      if (!STATE.session || STATE.session.id !== sessionId) break;
      const doc = await invoke<DocumentRow>("document_upload", { sessionId, path });
      if (!STATE.pendingAttachments.some((item) => item.id === doc.id)) {
        STATE.pendingAttachments.push(doc);
      }
      renderPendingAttachments();
    }
    el<HTMLTextAreaElement>("chat-input").focus();
  } catch (error) {
    toast(errorText(error), "error");
  } finally {
    STATE.uploading = false;
    updateChatControls();
  }
}

async function sendMessage(text: string, attachments: DocumentRow[] = []): Promise<void> {
  let clean = text.trim();
  if (!clean && attachments.length === 0) return;
  if (!STATE.session || isCurrentBusy() || STATE.uploading) return;
  const sessionId = STATE.session.id;
  if (!clean) clean = "Я прикрепил документ. Разбери его и уточни, что с ним нужно сделать.";
  const box = el("messages-inner");
  box.insertBefore(messageBubble(clean, "user", attachments), el("stream-bubble"));
  scrollMessages();
  STATE.streamText = "";
  el("stream-bubble").hidden = true;
  el("stream-bubble").innerHTML = "";
  setChatBusy(true, sessionId);
  try {
    await invoke("chat_send", {
      sessionId,
      message: clean,
      attachmentIds: attachments.map((doc) => doc.id),
    });
    await loadSessions();
  } catch (error) {
    const message = errorText(error);
    toast(message, "error");
    el("activity").hidden = false;
    el("activity").textContent = `Ошибка: ${message}`;
    if (STATE.session && STATE.session.id === sessionId && attachments.length > 0) {
      STATE.pendingAttachments = [
        ...attachments,
        ...STATE.pendingAttachments.filter((item) => !attachments.some((doc) => doc.id === item.id)),
      ];
      renderPendingAttachments();
    }
  } finally {
    setChatBusy(false, sessionId);
    if (STATE.session?.id === sessionId) {
      el("stream-bubble").hidden = true;
      STATE.streamText = "";
      await loadMessages();
    }
  }
}

// --- настройки ---

function fillModelSelect(selectId: string, models: ModelInfo[], preferred?: string): void {
  selectControl(selectId).setOptions(models, preferred);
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
      status.textContent = "Провайдер не вернул список. Введите модель вручную.";
      el("ob-model-row").hidden = true;
      el("ob-model-manual-row").hidden = false;
      return;
    }
    el("ob-model-row").hidden = false;
    el("ob-model-manual-row").hidden = true;
    fillModelSelect("ob-model", models);
    status.textContent = `Найдено моделей: ${models.length}`;
    applyContextFromSelect("ob-model", "ob-context");
  } catch (error) {
    status.textContent = errorText(error);
    el("ob-model-row").hidden = true;
    el("ob-model-manual-row").hidden = false;
  }
}

function applyContextFromSelect(selectId: string, contextInputId: string): void {
  const context = selectControl(selectId).getContext();
  if (context && context > 0) {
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
  const model = el("ob-model-row").hidden ? manualModel : selectControl("ob-model").getValue() || manualModel;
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
  selectControl("set-model").setSingle(s.model);
  el("skills-count").textContent = `${s.skills_count}`;
  await loadSkillsList();
  await loadWorkspaceFacts();
}

async function settingsLoadModels(): Promise<void> {
  const endpoint = el<HTMLInputElement>("set-endpoint").value.trim();
  const key = el<HTMLInputElement>("set-key").value;
  const status = el("set-models-status");
  if (!endpoint) {
    status.textContent = "Укажите endpoint.";
    return;
  }
  status.textContent = "Загружаем…";
  try {
    const models = await invoke<ModelInfo[]>("models_list", { endpoint, apiKey: key });
    if (models.length === 0) {
      status.textContent = "Список пуст. Введите модель вручную.";
      return;
    }
    fillModelSelect(
      "set-model",
      models,
      el<HTMLInputElement>("set-model-manual").value || STATE.settings?.model,
    );
    el<HTMLInputElement>("set-model-manual").value = selectControl("set-model").getValue();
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
  const selectModel = selectControl("set-model").getValue();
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
    else toast("Scrapling MCP не отвечает. Проверьте путь к серверу.", "error");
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

// --- находки ---

const FINDING_PRIORITY_LABEL: Record<string, string> = {
  blocker: "Блокер",
  important: "Важно",
  nice_to_have: "Желательно",
};

const FINDING_STATUS_LABEL: Record<string, string> = {
  new: "новое",
  still_open: "осталось",
  fixed: "исправлено",
  regressed: "регресс",
  not_checked: "не проверялось",
  ignored: "исключено",
};

const ASSIGNEE_LABEL: Record<string, string> = {
  programmer: "Программист",
  copywriter: "Копирайтер",
  content_manager: "Контент-менеджер",
  marketer: "Маркетолог",
  owner: "Владелец",
};

function findingMatchesFilter(item: FindingItem, filter: string): boolean {
  if (filter === "fixed") return item.run_status === "fixed";
  if (filter === "not_checked") return item.run_status === "not_checked";
  if (filter === "open") {
    return item.status === "open" && !["fixed", "not_checked", "ignored"].includes(item.run_status || "");
  }
  return true;
}

function renderFindings(): void {
  const auditBox = el("findings-audits");
  auditBox.replaceChildren();
  for (const audit of STATE.findingsAudits) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = `chip${audit.id === STATE.findingsAuditId ? " active" : ""}`;
    button.textContent = `#${audit.id} · ${formatDate(audit.started_at)} · ${AUDIT_STATUS_LABEL[audit.status] || audit.status}`;
    button.addEventListener("click", () => {
      STATE.findingsAuditId = audit.id;
      void loadFindingsForAudit(audit.id);
    });
    auditBox.append(button);
  }
  const list = el("findings-list");
  list.replaceChildren();
  const items = STATE.findingsItems.filter((item) => findingMatchesFilter(item, STATE.findingsFilter));
  if (items.length === 0) {
    const empty = document.createElement("p");
    empty.className = "findings-empty";
    empty.textContent = STATE.findingsAuditId ? "По этому фильтру находок нет." : "В сессии ещё не было аудита.";
    list.append(empty);
    return;
  }
  for (const item of items) {
    const card = document.createElement("article");
    card.className = "finding-item";
    const roles = item.assignees.map((role) => ASSIGNEE_LABEL[role] || role).join(", ") || "—";
    const runLabel = item.run_status ? FINDING_STATUS_LABEL[item.run_status] || item.run_status : "";
    card.innerHTML = `
      <div class="finding-item-head">
        <h3>${escapeHtml(item.title)}</h3>
        <span class="badge">${escapeHtml(FINDING_PRIORITY_LABEL[item.priority] || item.priority)}</span>
      </div>
      <div class="finding-item-meta">
        <span>${escapeHtml(item.category)}</span>
        <span>· ${escapeHtml(item.target)}</span>
        <span>· Кому: ${escapeHtml(roles)}</span>
        ${runLabel ? `<span>· ${escapeHtml(runLabel)}</span>` : ""}
      </div>
      <p>${escapeHtml(item.description)}</p>
      <p><strong>Рекомендация:</strong> ${escapeHtml(item.recommendation)}</p>
    `;
    const actions = document.createElement("div");
    actions.className = "finding-item-actions";
    const statusButton = (label: string, status: string) => {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "btn secondary small";
      button.textContent = label;
      button.addEventListener("click", async () => {
        try {
          await invoke("finding_set_status", { id: item.id, status });
          await loadSessions();
          if (STATE.findingsAuditId) await loadFindingsForAudit(STATE.findingsAuditId);
        } catch (error) {
          toast(errorText(error), "error");
        }
      });
      return button;
    };
    if (item.status === "open") {
      actions.append(statusButton("Исправлено", "fixed"), statusButton("Исключить", "ignored"));
    } else {
      actions.append(statusButton("Вернуть в работу", "open"));
    }
    card.append(actions);
    list.append(card);
  }
}

async function loadFindingsForAudit(auditId: number): Promise<void> {
  if (!STATE.session) return;
  STATE.findingsAuditId = auditId;
  try {
    STATE.findingsItems = await invoke<FindingItem[]>("audit_findings", {
      sessionId: STATE.session.id,
      auditId,
    });
  } catch (error) {
    toast(errorText(error), "error");
    STATE.findingsItems = [];
  }
  renderFindings();
}

async function loadFindingsTab(): Promise<void> {
  if (!STATE.session) return;
  try {
    STATE.findingsAudits = await invoke<AuditRow[]>("audits_list", { sessionId: STATE.session.id });
  } catch (error) {
    toast(errorText(error), "error");
    STATE.findingsAudits = [];
  }
  if (!STATE.findingsAuditId || !STATE.findingsAudits.some((audit) => audit.id === STATE.findingsAuditId)) {
    STATE.findingsAuditId = STATE.findingsAudits[0]?.id ?? null;
  }
  if (STATE.findingsAuditId) {
    STATE.findingsItems = await invoke<FindingItem[]>("audit_findings", {
      sessionId: STATE.session.id,
      auditId: STATE.findingsAuditId,
    }).catch(() => []);
  } else {
    STATE.findingsItems = [];
  }
  renderFindings();
}

async function exportFindings(format: "csv" | "json"): Promise<void> {
  if (!STATE.session || !STATE.findingsAuditId) {
    toast("Сначала выберите аудит", "error");
    return;
  }
  try {
    const result = await invoke<{ path: string; count: number }>("export_findings", {
      sessionId: STATE.session.id,
      auditId: STATE.findingsAuditId,
      format,
    });
    toast(`Экспортировано находок: ${result.count}. Файл: ${result.path}`);
  } catch (error) {
    toast(errorText(error), "error");
  }
}

// --- запуск ---

function bindUi(): void {
  document.querySelectorAll<HTMLButtonElement>(".tab").forEach((button) => {
    button.addEventListener("click", () => switchTab(button.dataset.tab || "chat"));
  });

  const obModelSelect = createSelect("ob-model");
  obModelSelect.onChange(() => applyContextFromSelect("ob-model", "ob-context"));
  const setModelSelect = createSelect("set-model");
  setModelSelect.onChange((value) => {
    el<HTMLInputElement>("set-model-manual").value = value;
    applyContextFromSelect("set-model", "set-context");
  });

  el("ob-load-models").addEventListener("click", () => void onboardingLoadModels());
  el("onboarding-form").addEventListener("submit", (event) => void onboardingSubmit(event));

  el("btn-new-session").addEventListener("click", () => openNewSessionForm());
  el("btn-create-first").addEventListener("click", () => openNewSessionForm());
  el("new-session-cancel").addEventListener("click", () => {
    const form = el("new-session-form");
    form.hidden = true;
    form.classList.remove("attention");
    el("new-session-status").hidden = true;
  });
  el("new-session-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    const url = el<HTMLInputElement>("new-session-url").value.trim();
    if (!url) return;
    const submit = el<HTMLButtonElement>("new-session-submit");
    submit.disabled = true;
    el("new-session-status").hidden = false;
    try {
      const structure = await invoke<SiteStructure>("site_structure_preview", { url });
      openStructureModal({ ...structure, inputUrl: url });
    } catch (error) {
      toast(errorText(error), "error");
    } finally {
      submit.disabled = false;
      el("new-session-status").hidden = true;
    }
  });
  el("structure-cancel").addEventListener("click", () => closeStructureModal());
  el("structure-start").addEventListener("click", async () => {
    if (!pendingStructure) return;
    const url = pendingStructure.inputUrl;
    const excluded = selectedExcludedSections();
    const start = el<HTMLButtonElement>("structure-start");
    start.disabled = true;
    try {
      const session = await invoke<Session>("session_create", { url, excludedSections: excluded });
      el<HTMLInputElement>("new-session-url").value = "";
      const form = el("new-session-form");
      form.hidden = true;
      form.classList.remove("attention");
      closeStructureModal(false);
      await loadSessions();
      await selectSession(session);
      const exclusionNote =
        excluded.length > 0
          ? ` Исключённые пользователем разделы (не обходить): ${excluded.join(", ")}.`
          : "";
      await sendMessage(
        `Сделай полный SEO-аудит сайта ${session.start_url}. Сначала вызови инструмент audit_start.${exclusionNote}`,
      );
    } catch (error) {
      toast(errorText(error), "error");
    } finally {
      start.disabled = false;
    }
  });
  document.addEventListener("click", (event) => {
  const link = (event.target as Element | null)?.closest<HTMLAnchorElement>("a[data-external]");
  if (!link) return;
  event.preventDefault();
  void invoke("open_external", { url: link.href }).catch((error) => toast(String(error)));
});

document.addEventListener("keydown", (event) => {
    const modal = el("structure-modal");
    if (modal.hidden) return;
    if (event.key === "Escape") {
      closeStructureModal();
      return;
    }
    if (event.key !== "Tab") return;
    const focusable = Array.from(
      modal.querySelectorAll<HTMLElement>(
        'button:not([disabled]), input:not([disabled]), [href], [tabindex]:not([tabindex="-1"])',
      ),
    ).filter((node) => node.offsetParent !== null);
    if (focusable.length === 0) return;
    const first = focusable[0];
    const last = focusable[focusable.length - 1];
    if (event.shiftKey && document.activeElement === first) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault();
      first.focus();
    }
  });
  el("session-search").addEventListener("input", () => renderSessions());

  el("chat-form").addEventListener("submit", (event) => {
    event.preventDefault();
    const input = el<HTMLTextAreaElement>("chat-input");
    const text = input.value;
    const attachments = [...STATE.pendingAttachments];
    if (!text.trim() && attachments.length === 0) return;
    if (!STATE.session || isCurrentBusy() || STATE.uploading) return;
    input.value = "";
    STATE.pendingAttachments = [];
    renderPendingAttachments();
    void sendMessage(text, attachments);
  });
  el("chat-attach").addEventListener("click", () => void attachFiles());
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

  el("set-load-models").addEventListener("click", () => void settingsLoadModels());
  el("settings-form").addEventListener("submit", (event) => void settingsSubmit(event));
  el("set-check").addEventListener("click", () => void checkComponents());
  el("refresh-status").addEventListener("click", () => void loadWorkspaceFacts());
  document.querySelectorAll<HTMLButtonElement>("#findings-filters .chip").forEach((button) => {
    button.addEventListener("click", () => {
      STATE.findingsFilter = button.dataset.filter || "all";
      document.querySelectorAll<HTMLButtonElement>("#findings-filters .chip").forEach((chip) => {
        chip.classList.toggle("active", chip === button);
      });
      renderFindings();
    });
  });
  el("findings-export-csv").addEventListener("click", () => void exportFindings("csv"));
  el("findings-export-json").addEventListener("click", () => void exportFindings("json"));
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
  } else if (!STATE.session) {
    updateEmptyState();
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
    sidebar.textContent = status.model_configured ? `База: v${status.schema_version}, скиллов: ${status.skills_count}` : "Модель не подключена";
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
