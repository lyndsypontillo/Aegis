<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from 'vue';

type SessionStatus = 'created' | 'starting' | 'active' | 'paused' | 'completed' | 'failed' | 'terminated';

interface Session {
  id: string;
  name: string;
  target_ip: string | null;
  status: SessionStatus;
  created_at: string;
  updated_at: string;
  tunnel: null | {
    id: string;
    kind: string;
    display_name: string;
    status: string;
  };
  stage: null | {
    id: string;
    status: string;
    shim_url: string | null;
    last_health_at: string | null;
    stage_pid: number | null;
    stage_slot: number | null;
    tap_name: string | null;
    host_ip: string | null;
    guest_ip: string | null;
  };
}

interface SessionEvent {
  id: string;
  kind: string;
  message: string;
  created_at: string;
}

interface ConversationMessage {
  id: string;
  role: 'user' | 'assistant' | 'system';
  content: string;
  created_at: string;
}

interface InteractiveTerminal {
  id: string;
  session_id: string;
  shim_session_id: string;
  command: string;
  purpose: string;
  status: string;
  created_at: string;
  updated_at: string;
  closed_at: string | null;
}

interface SessionRealtimeSnapshot {
  kind: 'snapshot';
  session: Session;
  events: SessionEvent[];
  messages: ConversationMessage[];
  interactive_sessions: InteractiveTerminal[];
  server_time: string;
}

type SessionRealtimeMessage =
  | SessionRealtimeSnapshot
  | { kind: 'agent_started'; request_id: string; server_time: string }
  | {
      kind: 'agent_progress';
      request_id: string;
      phase: string;
      message: string;
      command: AgentProgressCommand | null;
      server_time: string;
    }
  | { kind: 'agent_result'; request_id: string; result: AgentTurnResult; server_time: string }
  | { kind: 'agent_error'; request_id: string; error: string; server_time: string }
  | { kind: 'interactive_started'; request_id: string; terminal: InteractiveTerminal; server_time: string }
  | {
      kind: 'interactive_output';
      terminal_id: string;
      cursor: number;
      stream: string;
      data: string;
      time: string;
      server_time: string;
    }
  | { kind: 'interactive_stopped'; request_id: string; terminal_id: string; status: string; server_time: string }
  | { kind: 'interactive_error'; request_id: string; error: string; server_time: string }
  | { kind: 'error'; error: string; server_time?: string };

interface User {
  id: string;
  email: string;
  role: 'admin' | 'customer';
  created_at: string;
}

interface AdminStage {
  id: string;
  status: string;
  shim_url: string | null;
  last_health_at: string | null;
  stage_pid: number | null;
  stage_slot: number | null;
  tap_name: string | null;
  host_ip: string | null;
  guest_ip: string | null;
}

interface CommandResult {
  accepted?: boolean;
  exit_code: number | null;
  stdout: string;
  stderr: string;
}

interface AgentTurnResult {
  answer: string;
  commands: Array<{
    command: string;
    purpose: string;
    skipped: boolean;
    skip_reason: string | null;
    result: CommandResult | null;
  }>;
}

type AgentProgressCommand = AgentTurnResult['commands'][number] & {
  status: 'planned' | 'running' | 'completed' | 'skipped' | 'failed';
};

type ChatMessage =
  | { id: string; role: 'user'; content: string; createdAt: string }
  | { id: string; role: 'assistant'; content: string; createdAt: string; commands?: AgentTurnResult['commands'] }
  | { id: string; role: 'system'; content: string; createdAt: string };

const apiBase = '';
const email = ref('');
const password = ref('');
const token = ref(localStorage.getItem('aegis_token'));
const currentUser = ref<User | null>(JSON.parse(localStorage.getItem('aegis_user') ?? 'null'));
const viewMode = ref<'customer' | 'admin'>('customer');
const sessionName = ref('External assessment');
const targetIp = ref('');
const tunnelFileName = ref('');
const tunnelProfile = ref('');
const composer = ref('');
const newAdminEmail = ref('analyst@example.com');
const newAdminRole = ref<'admin' | 'customer'>('customer');
const newAdminPassword = ref('');
const sessions = ref<Session[]>([]);
const adminStages = ref<AdminStage[]>([]);
const adminUsers = ref<User[]>([]);
const selectedSessionId = ref<string | null>(null);
const events = ref<SessionEvent[]>([]);
const messages = ref<ChatMessage[]>([]);
const interactiveTerminals = ref<InteractiveTerminal[]>([]);
const activeTerminalId = ref<string | null>(null);
const terminalCommand = ref('');
const terminalInput = ref('');
const terminalOutput = ref<Record<string, string>>({});
const attachedTerminalIds = ref<Set<string>>(new Set());
const error = ref<string | null>(null);
const loading = ref(false);
const provisioning = ref(false);
const runningAgent = ref(false);
const chatScroll = ref<HTMLElement | null>(null);
const sessionSocket = ref<WebSocket | null>(null);
const sessionSocketSessionId = ref<string | null>(null);
const pendingInitialAssessmentSessionId = ref<string | null>(null);
const pendingAgentRequestId = ref<string | null>(null);
const thinkingStatus = ref('');
const thinkingCommands = ref<AgentProgressCommand[]>([]);
let sessionSocketReconnect: number | undefined;

const selectedSession = computed(() => sessions.value.find((session) => session.id === selectedSessionId.value) ?? null);
const isAdmin = computed(() => currentUser.value?.role === 'admin');
const staleChatStage = computed(() => {
  const session = selectedSession.value;
  if (!session) return false;
  if (!session.stage) return session.status === 'active';
  return ['destroyed', 'failed'].includes(session.stage.status) || (session.status === 'active' && !session.stage.stage_pid);
});
const activeChatSession = computed(() => selectedSession.value?.status === 'active' && !staleChatStage.value);
const resumableChatSession = computed(() => ['paused', 'failed'].includes(selectedSession.value?.status ?? '') || staleChatStage.value);
const canCreateAssessment = computed(() => sessionName.value.trim() && targetIp.value.trim() && tunnelProfile.value.trim());
const activeTerminal = computed(() => interactiveTerminals.value.find((terminal) => terminal.id === activeTerminalId.value) ?? null);
const terminalCanSend = computed(() => activeChatSession.value && activeTerminal.value?.status === 'running' && terminalInput.value.length > 0);

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(`${apiBase}${path}`, {
    ...init,
    headers: {
      'content-type': 'application/json',
      ...(token.value ? { authorization: `Bearer ${token.value}` } : {}),
      ...(init?.headers ?? {}),
    },
  });

  if (!response.ok) {
    const body = await response.json().catch(() => ({ error: response.statusText }));
    throw new Error(body.error ?? response.statusText);
  }

  if (response.status === 204) {
    return undefined as T;
  }

  return response.json() as Promise<T>;
}

function upsertSession(updated: Session) {
  const index = sessions.value.findIndex((session) => session.id === updated.id);
  if (index === -1) {
    sessions.value = [updated, ...sessions.value];
    return;
  }
  sessions.value[index] = updated;
}

function sessionWebSocketUrl(sessionId: string) {
  const base = apiBase ? new URL(apiBase, window.location.href) : new URL(window.location.href);
  base.protocol = base.protocol === 'https:' ? 'wss:' : 'ws:';
  base.pathname = `/api/sessions/${sessionId}/ws`;
  base.search = `token=${encodeURIComponent(token.value ?? '')}`;
  return base.toString();
}

function disconnectSessionSocket() {
  if (sessionSocketReconnect !== undefined) {
    window.clearTimeout(sessionSocketReconnect);
    sessionSocketReconnect = undefined;
  }
  sessionSocket.value?.close();
  sessionSocket.value = null;
  sessionSocketSessionId.value = null;
}

function resetInteractiveState() {
  interactiveTerminals.value = [];
  activeTerminalId.value = null;
  terminalCommand.value = '';
  terminalInput.value = '';
  terminalOutput.value = {};
  attachedTerminalIds.value = new Set();
}

function connectSessionSocket(sessionId: string) {
  if (!token.value) return;
  if (
    sessionSocket.value &&
    sessionSocketSessionId.value === sessionId &&
    (sessionSocket.value.readyState === WebSocket.CONNECTING ||
      sessionSocket.value.readyState === WebSocket.OPEN)
  ) {
    return;
  }

  disconnectSessionSocket();
  const socket = new WebSocket(sessionWebSocketUrl(sessionId));
  sessionSocket.value = socket;
  sessionSocketSessionId.value = sessionId;

  socket.onmessage = (event) => {
    void handleSessionSocketMessage(event);
  };

  socket.onclose = () => {
    if (sessionSocket.value !== socket) return;
    sessionSocket.value = null;
    sessionSocketSessionId.value = null;
    if (token.value && selectedSessionId.value === sessionId) {
      sessionSocketReconnect = window.setTimeout(() => connectSessionSocket(sessionId), 1500);
    }
  };
}

async function handleSessionSocketMessage(event: MessageEvent) {
    try {
      const message = JSON.parse(event.data) as SessionRealtimeMessage;
      switch (message.kind) {
        case 'snapshot':
          await applySessionSnapshot(message);
          return;
        case 'agent_started':
          if (!pendingAgentRequestId.value || pendingAgentRequestId.value === message.request_id) {
            runningAgent.value = true;
            pendingAgentRequestId.value = message.request_id;
            thinkingStatus.value = 'Planning next steps';
          }
          return;
        case 'agent_progress':
          handleAgentProgress(message.request_id, message.message, message.command);
          await scrollChat();
          return;
        case 'agent_result':
          handleAgentResult(message.request_id, message.result);
          await refreshEvents();
          await scrollChat();
          return;
        case 'agent_error':
          if (!pendingAgentRequestId.value || pendingAgentRequestId.value === message.request_id) {
            error.value = message.error;
            runningAgent.value = false;
            pendingAgentRequestId.value = null;
            thinkingStatus.value = '';
          }
          return;
        case 'interactive_started':
          upsertInteractiveTerminal(message.terminal);
          activeTerminalId.value = message.terminal.id;
          terminalOutput.value[message.terminal.id] = terminalOutput.value[message.terminal.id] ?? '';
          attachedTerminalIds.value.add(message.terminal.id);
          return;
        case 'interactive_output':
          appendTerminalOutput(message.terminal_id, message.data);
          await scrollChat();
          return;
        case 'interactive_stopped':
          updateTerminalStatus(message.terminal_id, message.status);
          return;
        case 'interactive_error':
          error.value = message.error;
          return;
        case 'error':
          error.value = message.error;
          return;
      }
    } catch {
      error.value = 'Received an invalid session update';
    }
}

function handleAgentProgress(requestId: string, status: string, command: AgentProgressCommand | null) {
  if (pendingAgentRequestId.value && pendingAgentRequestId.value !== requestId) {
    return;
  }

  runningAgent.value = true;
  pendingAgentRequestId.value = requestId;
  thinkingStatus.value = status;
  if (!command) return;

  const index = thinkingCommands.value.findIndex((item) => item.command === command.command);
  if (index === -1) {
    thinkingCommands.value.push(command);
  } else {
    thinkingCommands.value[index] = command;
  }
}

function handleAgentResult(requestId: string, result: AgentTurnResult) {
  if (pendingAgentRequestId.value && pendingAgentRequestId.value !== requestId) {
    return;
  }

  messages.value.push({
    id: crypto.randomUUID(),
    role: 'assistant',
    content: result.answer,
    commands: result.commands,
    createdAt: new Date().toISOString(),
  });
  runningAgent.value = false;
  pendingAgentRequestId.value = null;
  thinkingStatus.value = '';
  thinkingCommands.value = [];
}

async function ensureOpenSessionSocket(sessionId: string): Promise<WebSocket> {
  connectSessionSocket(sessionId);
  const socket = sessionSocket.value;
  if (!socket) {
    throw new Error('Session realtime channel is unavailable');
  }

  if (socket.readyState === WebSocket.OPEN) {
    return socket;
  }

  if (socket.readyState !== WebSocket.CONNECTING) {
    throw new Error('Session realtime channel is not connected');
  }

  return new Promise((resolve, reject) => {
    const timeout = window.setTimeout(() => {
      cleanup();
      reject(new Error('Timed out connecting to the session realtime channel'));
    }, 10000);

    const cleanup = () => {
      window.clearTimeout(timeout);
      socket.removeEventListener('open', onOpen);
      socket.removeEventListener('error', onError);
      socket.removeEventListener('close', onClose);
    };
    const onOpen = () => {
      cleanup();
      resolve(socket);
    };
    const onError = () => {
      cleanup();
      reject(new Error('Session realtime channel failed to connect'));
    };
    const onClose = () => {
      cleanup();
      reject(new Error('Session realtime channel closed before it connected'));
    };

    socket.addEventListener('open', onOpen);
    socket.addEventListener('error', onError);
    socket.addEventListener('close', onClose);
  });
}

async function applySessionSnapshot(snapshot: SessionRealtimeSnapshot) {
  upsertSession(snapshot.session);
  if (selectedSessionId.value === snapshot.session.id) {
    events.value = snapshot.events;
    interactiveTerminals.value = snapshot.interactive_sessions ?? [];
    if (!activeTerminalId.value && interactiveTerminals.value.length > 0) {
      activeTerminalId.value = interactiveTerminals.value[interactiveTerminals.value.length - 1].id;
    }
    attachRunningTerminals();
    if (!pendingAgentRequestId.value && snapshot.messages) {
      messages.value = snapshot.messages.map(conversationMessageToChat);
    }
  }

  if (pendingInitialAssessmentSessionId.value !== snapshot.session.id) {
    return;
  }

  if (snapshot.session.status === 'active') {
    pendingInitialAssessmentSessionId.value = null;
    provisioning.value = false;
    addSystemMessage('Stage is ready. Starting initial assessment.');
    await sendAgentMessage(initialAssessmentPrompt(), false);
    return;
  }

  if (matchesTerminalStartupStatus(snapshot.session.status)) {
    const failure = [...snapshot.events]
      .reverse()
      .find((event) => event.kind === 'stage' && event.message.toLowerCase().includes('failed'));
    pendingInitialAssessmentSessionId.value = null;
    provisioning.value = false;
    error.value = failure?.message ?? `Stage startup ended with status: ${snapshot.session.status}`;
  }
}

function conversationMessageToChat(message: ConversationMessage): ChatMessage {
  return {
    id: message.id,
    role: message.role,
    content: message.content,
    createdAt: message.created_at,
  } as ChatMessage;
}

function matchesTerminalStartupStatus(status: SessionStatus) {
  return ['failed', 'terminated', 'paused', 'completed'].includes(status);
}

async function refreshSessions() {
  sessions.value = await request<Session[]>('/api/sessions');
  if (!selectedSessionId.value && sessions.value.length > 0) {
    selectedSessionId.value = sessions.value[0].id;
  }
  await refreshEvents();
  await refreshMessages();
}

async function refreshAdmin() {
  const [stages, users] = await Promise.all([
    request<AdminStage[]>('/api/admin/stages'),
    request<User[]>('/api/admin/users'),
  ]);
  adminStages.value = stages;
  adminUsers.value = users;
}

async function refreshEvents() {
  if (!selectedSessionId.value) {
    events.value = [];
    return;
  }
  events.value = await request<SessionEvent[]>(`/api/sessions/${selectedSessionId.value}/events`);
}

async function refreshMessages() {
  if (!selectedSessionId.value) {
    messages.value = [];
    return;
  }
  const stored = await request<ConversationMessage[]>(`/api/sessions/${selectedSessionId.value}/messages`);
  messages.value = stored.map(conversationMessageToChat);
}

async function run(action: () => Promise<void>) {
  loading.value = true;
  error.value = null;
  try {
    await action();
  } catch (caught) {
    error.value = caught instanceof Error ? caught.message : 'Unexpected error';
  } finally {
    loading.value = false;
  }
}

async function login() {
  await run(async () => {
    const response = await request<{ token: string; user: User }>('/api/auth/login', {
      method: 'POST',
      body: JSON.stringify({ email: email.value, password: password.value }),
    });
    token.value = response.token;
    currentUser.value = response.user;
    viewMode.value = 'customer';
    localStorage.setItem('aegis_token', response.token);
    localStorage.setItem('aegis_user', JSON.stringify(response.user));
    await refreshSessions();
  });
}

function logout() {
  disconnectSessionSocket();
  token.value = null;
  currentUser.value = null;
  sessions.value = [];
  adminStages.value = [];
  adminUsers.value = [];
  selectedSessionId.value = null;
  events.value = [];
  messages.value = [];
  resetInteractiveState();
  pendingInitialAssessmentSessionId.value = null;
  pendingAgentRequestId.value = null;
  provisioning.value = false;
  runningAgent.value = false;
  thinkingStatus.value = '';
  thinkingCommands.value = [];
  localStorage.removeItem('aegis_token');
  localStorage.removeItem('aegis_user');
}

function newAssessment() {
  disconnectSessionSocket();
  selectedSessionId.value = null;
  events.value = [];
  messages.value = [];
  resetInteractiveState();
  pendingInitialAssessmentSessionId.value = null;
  pendingAgentRequestId.value = null;
  provisioning.value = false;
  runningAgent.value = false;
  thinkingStatus.value = '';
  thinkingCommands.value = [];
  error.value = null;
}

async function handleTunnelFile(event: Event) {
  const input = event.target as HTMLInputElement;
  const file = input.files?.[0];
  if (!file) return;

  tunnelFileName.value = file.name;
  tunnelProfile.value = await file.text();
}

async function startAssessment() {
  if (!canCreateAssessment.value) return;

  provisioning.value = true;
  error.value = null;
  messages.value = [];
  resetInteractiveState();
  pendingAgentRequestId.value = null;
  runningAgent.value = false;
  thinkingStatus.value = '';
  thinkingCommands.value = [];
  try {
    const session = await request<Session>('/api/sessions', {
      method: 'POST',
      body: JSON.stringify({
        name: sessionName.value,
        target_ip: targetIp.value,
      }),
    });
    selectedSessionId.value = session.id;
    upsertSession(session);
    await request(`/api/sessions/${session.id}/tunnel/openvpn`, {
      method: 'POST',
      body: JSON.stringify({
        display_name: tunnelFileName.value || 'OpenVPN profile',
        openvpn_profile: tunnelProfile.value,
      }),
    });
    await refreshSessions();
    connectSessionSocket(session.id);
    pendingInitialAssessmentSessionId.value = session.id;
    addSystemMessage('Stage is being prepared and the VPN tunnel is connecting.');
    upsertSession(await request<Session>(`/api/sessions/${session.id}/start`, { method: 'POST' }));
    await refreshSessions();
  } catch (caught) {
    pendingInitialAssessmentSessionId.value = null;
    provisioning.value = false;
    error.value = caught instanceof Error ? caught.message : 'Unexpected error';
    await refreshSessions().catch(() => undefined);
  }
}

function initialAssessmentPrompt() {
  const target = selectedSession.value?.target_ip ?? targetIp.value;
  return `Run an initial, read-only assessment for ${target}. Verify tunnel routing, identify the local stage context, and perform safe discovery against only this target. Summarize findings, uncertainty, and next recommended checks.`;
}

async function stopSession() {
  if (!selectedSessionId.value) return;
  await run(async () => {
    addSystemMessage('Pause requested. Dismissing the stage.');
    await request(`/api/sessions/${selectedSessionId.value}/stop`, { method: 'POST' });
    await refreshSessions();
    addSystemMessage('Stage paused. Resume it to respawn a blank slate VM.');
  });
}

async function resumeSession() {
  if (!selectedSessionId.value) return;
  loading.value = true;
  provisioning.value = true;
  error.value = null;
  const sessionId = selectedSessionId.value;
  try {
    pendingInitialAssessmentSessionId.value = sessionId;
    resetInteractiveState();
    connectSessionSocket(sessionId);
    addSystemMessage('Resuming the stage with a fresh VM.');
    upsertSession(await request<Session>(`/api/sessions/${sessionId}/resume`, { method: 'POST' }));
    await refreshSessions();
  } catch (caught) {
    pendingInitialAssessmentSessionId.value = null;
    provisioning.value = false;
    error.value = caught instanceof Error ? caught.message : 'Unexpected error';
  } finally {
    loading.value = false;
  }
}

async function sendComposer() {
  const content = composer.value.trim();
  if (!content) return;
  composer.value = '';
  await sendAgentMessage(content, true);
}

async function sendAgentMessage(content: string, includeUserMessage: boolean) {
  if (!selectedSessionId.value) return;

  const sessionId = selectedSessionId.value;
  const requestId = crypto.randomUUID();
  error.value = null;
  runningAgent.value = true;
  pendingAgentRequestId.value = requestId;
  thinkingStatus.value = 'Queueing agent turn';
  thinkingCommands.value = [];
  if (includeUserMessage) {
    messages.value.push({ id: crypto.randomUUID(), role: 'user', content, createdAt: new Date().toISOString() });
  }
  await scrollChat();

  try {
    const socket = await ensureOpenSessionSocket(sessionId);
    socket.send(JSON.stringify({ kind: 'agent_message', request_id: requestId, message: content }));
  } catch (caught) {
    error.value = caught instanceof Error ? caught.message : 'Unexpected error';
    runningAgent.value = false;
    pendingAgentRequestId.value = null;
  }
}

function addSystemMessage(content: string) {
  messages.value.push({ id: crypto.randomUUID(), role: 'system', content, createdAt: new Date().toISOString() });
}

function commandStatusLabel(status: AgentProgressCommand['status']) {
  switch (status) {
    case 'running':
      return 'Running';
    case 'completed':
      return 'Done';
    case 'failed':
      return 'Failed';
    case 'skipped':
      return 'Skipped';
    default:
      return 'Planned';
  }
}

function commandOutput(result: CommandResult | null | undefined) {
  if (!result) return 'waiting for output';
  const parts = [result.stdout, result.stderr].filter((value) => value?.trim());
  return parts.length ? parts.join('\n') : 'no output';
}

function upsertInteractiveTerminal(updated: InteractiveTerminal) {
  const index = interactiveTerminals.value.findIndex((terminal) => terminal.id === updated.id);
  if (index === -1) {
    interactiveTerminals.value.push(updated);
    return;
  }
  interactiveTerminals.value[index] = updated;
}

function updateTerminalStatus(terminalId: string, status: string) {
  const terminal = interactiveTerminals.value.find((item) => item.id === terminalId);
  if (terminal) {
    terminal.status = status;
  }
}

function appendTerminalOutput(terminalId: string, data: string) {
  const current = terminalOutput.value[terminalId] ?? '';
  const next = `${current}${data}`;
  terminalOutput.value[terminalId] = next.length > 120_000 ? next.slice(-120_000) : next;
}

function attachRunningTerminals() {
  for (const terminal of interactiveTerminals.value) {
    if (terminal.status !== 'running' || attachedTerminalIds.value.has(terminal.id)) continue;
    attachedTerminalIds.value.add(terminal.id);
    void sendSessionSocketMessage({
      kind: 'interactive_attach',
      request_id: crypto.randomUUID(),
      terminal_id: terminal.id,
    });
  }
}

async function sendSessionSocketMessage(payload: unknown) {
  if (!selectedSessionId.value) return;
  const socket = await ensureOpenSessionSocket(selectedSessionId.value);
  socket.send(JSON.stringify(payload));
}

async function startInteractiveTerminal() {
  const command = terminalCommand.value.trim();
  if (!command || !activeChatSession.value) return;
  error.value = null;
  try {
    await sendSessionSocketMessage({
      kind: 'interactive_start',
      request_id: crypto.randomUUID(),
      command,
      purpose: 'Operator interactive terminal',
    });
    terminalCommand.value = '';
  } catch (caught) {
    error.value = caught instanceof Error ? caught.message : 'Unexpected error';
  }
}

async function sendTerminalInput() {
  if (!activeTerminal.value || !terminalCanSend.value) return;
  const data = terminalInput.value.endsWith('\n') ? terminalInput.value : `${terminalInput.value}\n`;
  terminalInput.value = '';
  try {
    await sendSessionSocketMessage({
      kind: 'interactive_input',
      request_id: crypto.randomUUID(),
      terminal_id: activeTerminal.value.id,
      data,
    });
  } catch (caught) {
    error.value = caught instanceof Error ? caught.message : 'Unexpected error';
  }
}

async function stopActiveTerminal() {
  if (!activeTerminal.value) return;
  try {
    await sendSessionSocketMessage({
      kind: 'interactive_stop',
      request_id: crypto.randomUUID(),
      terminal_id: activeTerminal.value.id,
    });
  } catch (caught) {
    error.value = caught instanceof Error ? caught.message : 'Unexpected error';
  }
}

async function scrollChat() {
  await nextTick();
  if (chatScroll.value) {
    chatScroll.value.scrollTop = chatScroll.value.scrollHeight;
  }
}

async function selectSession(sessionId: string) {
  selectedSessionId.value = sessionId;
  messages.value = [];
  resetInteractiveState();
  pendingAgentRequestId.value = null;
  runningAgent.value = false;
  thinkingStatus.value = '';
  thinkingCommands.value = [];
  connectSessionSocket(sessionId);
  await refreshEvents();
  await refreshMessages();
}

async function createAdminUser() {
  await run(async () => {
    await request<User>('/api/admin/users', {
      method: 'POST',
      body: JSON.stringify({
        email: newAdminEmail.value,
        role: newAdminRole.value,
        password: newAdminPassword.value,
      }),
    });
    await refreshAdmin();
  });
}

async function terminateAdminStage(stageId: string) {
  await run(async () => {
    await request(`/api/admin/stages/${stageId}/terminate`, { method: 'POST' });
    await refreshAdmin();
    await refreshSessions();
  });
}

onMounted(async () => {
  if (token.value) {
    await refreshSessions().catch(() => logout());
    if (selectedSessionId.value) {
      connectSessionSocket(selectedSessionId.value);
    }
  }
});

onBeforeUnmount(() => {
  disconnectSessionSocket();
});
</script>

<template>
  <main v-if="!currentUser" class="login-page">
    <section class="login-panel">
      <div>
        <p class="eyebrow">Project Aegis</p>
        <h1>Security Agent Console</h1>
      </div>
      <p>Access is provisioned by an administrator.</p>
      <label>
        Email
        <input v-model="email" type="email" autocomplete="username" />
      </label>
      <label>
        Password
        <input v-model="password" type="password" autocomplete="current-password" @keyup.enter="login" />
      </label>
      <button :disabled="loading" @click="login">Log in</button>
      <p v-if="error" class="error">{{ error }}</p>
    </section>
  </main>

  <main v-else class="app-shell">
    <aside class="sidebar">
      <div class="brand">
        <p class="eyebrow">Project Aegis</p>
        <h1>Assessments</h1>
      </div>

      <button class="new-chat" :disabled="provisioning" @click="newAssessment">New assessment</button>

      <nav class="session-list">
        <button
          v-for="session in sessions"
          :key="session.id"
          class="session-item"
          :class="{ active: session.id === selectedSessionId }"
          @click="selectSession(session.id)"
        >
          <span>{{ session.name }}</span>
          <small>{{ session.status }}</small>
        </button>
      </nav>

      <div class="sidebar-footer">
        <div class="operator">
          <span>{{ currentUser.email }}</span>
          <strong>{{ currentUser.role }}</strong>
        </div>
        <div v-if="isAdmin" class="mode-switch">
          <button :class="{ secondary: viewMode !== 'customer' }" @click="viewMode = 'customer'">Chat</button>
          <button :class="{ secondary: viewMode !== 'admin' }" @click="viewMode = 'admin'; refreshAdmin()">Admin</button>
        </div>
        <button class="secondary" :disabled="loading" @click="logout">Log out</button>
      </div>
    </aside>

    <section v-if="viewMode === 'customer'" class="chat-workspace">
      <header class="chat-header">
        <div>
          <p class="eyebrow">{{ selectedSession?.target_ip ?? 'Customer tunnel' }}</p>
          <h2>{{ selectedSession?.name ?? 'New assessment' }}</h2>
        </div>
        <button v-if="activeChatSession" class="danger" :disabled="loading || provisioning" @click="stopSession">Pause</button>
        <button v-else-if="resumableChatSession" :disabled="loading || provisioning" @click="resumeSession">Resume</button>
      </header>

      <p v-if="error" class="error inline-error">{{ error }}</p>

      <section v-if="!selectedSession && !provisioning" class="start-screen">
        <form class="assessment-form" @submit.prevent="startAssessment">
          <h2>Start a security assessment</h2>
          <label>
            Session name
            <input v-model="sessionName" placeholder="External assessment" />
          </label>
          <label>
            Initial target IP
            <input v-model="targetIp" inputmode="decimal" placeholder="10.8.0.25" />
          </label>
          <label>
            OpenVPN config
            <input type="file" accept=".ovpn,.conf,.txt" @change="handleTunnelFile" />
          </label>
          <div v-if="tunnelFileName" class="file-chip">{{ tunnelFileName }}</div>
          <button :disabled="!canCreateAssessment">Create session</button>
        </form>
      </section>

      <section v-else-if="provisioning" class="provisioning">
        <div class="spinner" />
        <h2>Preparing isolated Kali stage</h2>
        <p>Starting the VM, connecting the OpenVPN tunnel, and handing the stage to the agent.</p>
      </section>

      <section v-else class="conversation">
        <div ref="chatScroll" class="messages">
          <article v-if="messages.length === 0" class="empty-chat">
            <h2>{{ activeChatSession ? 'Ready for assessment' : 'Assessment paused' }}</h2>
            <p>{{ activeChatSession ? 'Ask Aegis what to verify next.' : 'Resume this assessment to spawn a fresh stage.' }}</p>
          </article>

          <article v-for="message in messages" :key="message.id" class="message" :class="message.role">
            <div class="message-body">
              <p>{{ message.content }}</p>
              <div v-if="message.role === 'assistant' && message.commands?.length" class="command-stack">
                <details v-for="item in message.commands" :key="item.command">
                  <summary>{{ item.purpose }}</summary>
                  <code>{{ item.command }}</code>
                  <pre v-if="item.skipped">{{ item.skip_reason }}</pre>
                  <pre v-else>{{ commandOutput(item.result) }}</pre>
                </details>
              </div>
            </div>
          </article>

          <article v-if="runningAgent" class="message assistant">
            <div class="message-body thinking-panel">
              <div class="thinking-header">
                <strong>Thinking</strong>
                <div class="typing">
                  <span />
                  <span />
                  <span />
                </div>
              </div>
              <p v-if="thinkingStatus">{{ thinkingStatus }}</p>
              <div v-if="thinkingCommands.length" class="command-stack">
                <details
                  v-for="item in thinkingCommands"
                  :key="item.command"
                  :open="item.status === 'running' || item.status === 'failed'"
                >
                  <summary>{{ commandStatusLabel(item.status) }} · {{ item.purpose }}</summary>
                  <code>{{ item.command }}</code>
                  <pre v-if="item.skipped">{{ item.skip_reason }}</pre>
                  <pre v-else>{{ commandOutput(item.result) }}</pre>
                </details>
              </div>
            </div>
          </article>
        </div>

        <section class="terminal-workbench" v-if="activeChatSession">
          <div class="terminal-launch">
            <input
              v-model="terminalCommand"
              placeholder="telnet 10.8.0.25 23"
              @keydown.enter.prevent="startInteractiveTerminal"
            />
            <button :disabled="!terminalCommand.trim()" @click="startInteractiveTerminal">Start terminal</button>
          </div>

          <div v-if="interactiveTerminals.length" class="terminal-console">
            <div class="terminal-tabs">
              <button
                v-for="terminal in interactiveTerminals"
                :key="terminal.id"
                :class="{ active: terminal.id === activeTerminalId }"
                @click="activeTerminalId = terminal.id"
              >
                {{ terminal.command }}
                <span>{{ terminal.status }}</span>
              </button>
              <button class="danger" :disabled="!activeTerminal || activeTerminal.status !== 'running'" @click="stopActiveTerminal">
                Stop
              </button>
            </div>
            <pre class="terminal-output">{{ terminalOutput[activeTerminalId ?? ''] || 'waiting for terminal output' }}</pre>
            <div class="terminal-input">
              <input
                v-model="terminalInput"
                :disabled="!activeTerminal || activeTerminal.status !== 'running'"
                placeholder="send input"
                @keydown.enter.prevent="sendTerminalInput"
              />
              <button :disabled="!terminalCanSend" @click="sendTerminalInput">Send</button>
            </div>
          </div>
        </section>

        <form class="composer" @submit.prevent="sendComposer">
          <textarea
            v-model="composer"
            :disabled="!activeChatSession || runningAgent"
            rows="1"
            placeholder="Ask Aegis what to check next"
            @keydown.enter.exact.prevent="sendComposer"
          />
          <button :disabled="!activeChatSession || runningAgent || !composer.trim()">Send</button>
        </form>
      </section>
    </section>

    <section v-else class="admin-workspace">
      <header class="chat-header">
        <div>
          <p class="eyebrow">Administration</p>
          <h2>Operations Overview</h2>
        </div>
        <button :disabled="loading" @click="refreshAdmin">Refresh</button>
      </header>

      <p v-if="error" class="error inline-error">{{ error }}</p>

      <div class="admin-grid">
        <section class="panel admin-wide">
          <h3>Stages</h3>
          <div class="table">
            <div class="table-row table-head">
              <span>Status</span>
              <span>Slot</span>
              <span>Guest</span>
              <span>Shim</span>
              <span>Action</span>
            </div>
            <div v-for="stage in adminStages" :key="stage.id" class="table-row">
              <span>{{ stage.status }}</span>
              <span>{{ stage.stage_slot ?? 'n/a' }}</span>
              <span>{{ stage.guest_ip ?? 'n/a' }}</span>
              <span>{{ stage.shim_url ?? 'n/a' }}</span>
              <button class="danger" :disabled="loading || stage.status === 'destroyed'" @click="terminateAdminStage(stage.id)">
                Terminate
              </button>
            </div>
          </div>
        </section>

        <section class="panel admin-wide">
          <h3>Sessions</h3>
          <div class="table">
            <div class="table-row table-head">
              <span>Name</span>
              <span>Status</span>
              <span>Target</span>
              <span>Tunnel</span>
              <span>Updated</span>
            </div>
            <div v-for="session in sessions" :key="session.id" class="table-row">
              <span>{{ session.name }}</span>
              <span>{{ session.status }}</span>
              <span>{{ session.target_ip ?? 'n/a' }}</span>
              <span>{{ session.tunnel?.status ?? 'none' }}</span>
              <span>{{ new Date(session.updated_at).toLocaleString() }}</span>
            </div>
          </div>
        </section>

        <section class="panel">
          <h3>Create User</h3>
          <label>
            Email
            <input v-model="newAdminEmail" type="email" />
          </label>
          <label>
            Role
            <select v-model="newAdminRole">
              <option value="customer">customer</option>
              <option value="admin">admin</option>
            </select>
          </label>
          <label>
            Initial password
            <input v-model="newAdminPassword" type="password" autocomplete="new-password" />
          </label>
          <button :disabled="loading" @click="createAdminUser">Save User</button>
        </section>

        <section class="panel admin-users">
          <h3>Users</h3>
          <ol>
            <li v-for="user in adminUsers" :key="user.id">
              <time>{{ new Date(user.created_at).toLocaleDateString() }}</time>
              <span>{{ user.role }}</span>
              <p>{{ user.email }}</p>
            </li>
          </ol>
        </section>
      </div>
    </section>
  </main>
</template>
