<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';

type SessionStatus = 'created' | 'starting' | 'active' | 'completed' | 'failed' | 'terminated';

interface Session {
  id: string;
  name: string;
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

const apiBase = '';
const email = ref('');
const password = ref('');
const token = ref(localStorage.getItem('aegis_token'));
const currentUser = ref<User | null>(JSON.parse(localStorage.getItem('aegis_user') ?? 'null'));
const viewMode = ref<'customer' | 'admin'>('customer');
const sessionName = ref('External assessment');
const tunnelName = ref('Customer OpenVPN');
const tunnelProfile = ref('client\nremote vpn.example.com 1194\nproto udp\n');
const agentMessage = ref('Check the stage tunnel status and summarize what network context is available.');
const command = ref('id && ip route');
const newAdminEmail = ref('analyst@example.com');
const newAdminRole = ref<'admin' | 'customer'>('customer');
const newAdminPassword = ref('');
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

const commandResult = ref<CommandResult | null>(null);
const agentResult = ref<AgentTurnResult | null>(null);
const sessions = ref<Session[]>([]);
const adminStages = ref<AdminStage[]>([]);
const adminUsers = ref<User[]>([]);
const selectedSessionId = ref<string | null>(null);
const events = ref<SessionEvent[]>([]);
const error = ref<string | null>(null);
const loading = ref(false);

const selectedSession = computed(() => sessions.value.find((session) => session.id === selectedSessionId.value) ?? null);
const isAdmin = computed(() => currentUser.value?.role === 'admin');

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

async function refreshSessions() {
  sessions.value = await request<Session[]>('/api/sessions');
  if (!selectedSessionId.value && sessions.value.length > 0) {
    selectedSessionId.value = sessions.value[0].id;
  }
  await refreshEvents();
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
    localStorage.setItem('aegis_token', response.token);
    localStorage.setItem('aegis_user', JSON.stringify(response.user));
    await refreshSessions();
    if (response.user.role === 'admin') {
      viewMode.value = 'admin';
      await refreshAdmin();
    }
  });
}

function logout() {
  token.value = null;
  currentUser.value = null;
  sessions.value = [];
  adminStages.value = [];
  adminUsers.value = [];
  selectedSessionId.value = null;
  events.value = [];
  localStorage.removeItem('aegis_token');
  localStorage.removeItem('aegis_user');
}

async function createSession() {
  await run(async () => {
    const session = await request<Session>('/api/sessions', {
      method: 'POST',
      body: JSON.stringify({ name: sessionName.value }),
    });
    selectedSessionId.value = session.id;
    await refreshSessions();
  });
}

async function uploadTunnel() {
  if (!selectedSessionId.value) return;
  await run(async () => {
    await request(`/api/sessions/${selectedSessionId.value}/tunnel/openvpn`, {
      method: 'POST',
      body: JSON.stringify({
        display_name: tunnelName.value,
        openvpn_profile: tunnelProfile.value,
      }),
    });
    await refreshSessions();
  });
}

async function startSession() {
  if (!selectedSessionId.value) return;
  await run(async () => {
    await request(`/api/sessions/${selectedSessionId.value}/start`, { method: 'POST' });
    await refreshSessions();
  });
}

async function stopSession() {
  if (!selectedSessionId.value) return;
  await run(async () => {
    await request(`/api/sessions/${selectedSessionId.value}/stop`, { method: 'POST' });
    await refreshSessions();
  });
}

async function runCommand() {
  if (!selectedSessionId.value) return;
  await run(async () => {
    commandResult.value = await request<CommandResult>(`/api/sessions/${selectedSessionId.value}/agent/commands`, {
      method: 'POST',
      body: JSON.stringify({
        command: command.value,
        timeout_seconds: 30,
      }),
    });
    await refreshEvents();
  });
}

async function runAgentTurn() {
  if (!selectedSessionId.value) return;
  await run(async () => {
    agentResult.value = await request<AgentTurnResult>(`/api/sessions/${selectedSessionId.value}/agent/messages`, {
      method: 'POST',
      body: JSON.stringify({
        message: agentMessage.value,
      }),
    });
    await refreshEvents();
  });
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
  }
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

  <main v-else class="shell">
    <aside class="sidebar">
      <div>
        <p class="eyebrow">Project Aegis</p>
        <h1>Security Agent Console</h1>
      </div>

      <div class="operator">
        <span>{{ currentUser.email }}</span>
        <strong>{{ currentUser.role }}</strong>
      </div>
      <button class="secondary" :disabled="loading" @click="logout">Log out</button>

      <div v-if="isAdmin" class="mode-switch">
        <button :class="{ secondary: viewMode !== 'customer' }" @click="viewMode = 'customer'">Console</button>
        <button :class="{ secondary: viewMode !== 'admin' }" @click="viewMode = 'admin'; refreshAdmin()">Admin</button>
      </div>

      <section>
        <h2>Sessions</h2>
        <div class="session-list">
          <button
            v-for="session in sessions"
            :key="session.id"
            class="session-item"
            :class="{ active: session.id === selectedSessionId }"
            @click="selectedSessionId = session.id; refreshEvents()"
          >
            <span>{{ session.name }}</span>
            <strong>{{ session.status }}</strong>
          </button>
        </div>
      </section>
    </aside>

    <section v-if="viewMode === 'customer'" class="workspace">
      <header class="topbar">
        <div>
          <p class="eyebrow">Customer Assessment</p>
          <h2>{{ selectedSession?.name ?? 'No session selected' }}</h2>
        </div>
        <div class="actions">
          <button :disabled="loading || !selectedSession" @click="startSession">Start</button>
          <button class="danger" :disabled="loading || !selectedSession" @click="stopSession">Terminate</button>
        </div>
      </header>

      <p v-if="error" class="error">{{ error }}</p>

      <div class="grid">
        <section class="panel">
          <h3>Create Session</h3>
          <label>
            Name
            <input v-model="sessionName" />
          </label>
          <button :disabled="loading" @click="createSession">Create</button>
        </section>

        <section class="panel">
          <h3>Connection Tunnel</h3>
          <label>
            Display name
            <input v-model="tunnelName" />
          </label>
          <label>
            OpenVPN profile
            <textarea v-model="tunnelProfile" rows="6" />
          </label>
          <button :disabled="loading || !selectedSession" @click="uploadTunnel">Upload OpenVPN</button>
        </section>

        <section class="panel">
          <h3>Stage</h3>
          <dl v-if="selectedSession">
            <div>
              <dt>Session</dt>
              <dd>{{ selectedSession.status }}</dd>
            </div>
            <div>
              <dt>Tunnel</dt>
              <dd>{{ selectedSession.tunnel?.status ?? 'not uploaded' }}</dd>
            </div>
            <div>
              <dt>Stage</dt>
              <dd>{{ selectedSession.stage?.status ?? 'not provisioned' }}</dd>
            </div>
            <div>
              <dt>Shim</dt>
              <dd>{{ selectedSession.stage?.shim_url ?? 'unavailable' }}</dd>
            </div>
            <div>
              <dt>Slot</dt>
              <dd>{{ selectedSession.stage?.stage_slot ?? 'unassigned' }}</dd>
            </div>
            <div>
              <dt>TAP</dt>
              <dd>{{ selectedSession.stage?.tap_name ?? 'unassigned' }}</dd>
            </div>
          </dl>
        </section>

        <section class="panel agent">
          <h3>AI Agent</h3>
          <label>
            Task
            <textarea v-model="agentMessage" rows="4" />
          </label>
          <button :disabled="loading || !selectedSession?.stage" @click="runAgentTurn">Run Agent</button>
          <div v-if="agentResult" class="agent-result">
            <p>{{ agentResult.answer }}</p>
            <ol>
              <li v-for="item in agentResult.commands" :key="item.command">
                <strong>{{ item.purpose }}</strong>
                <code>{{ item.command }}</code>
                <span v-if="item.skipped">{{ item.skip_reason }}</span>
                <pre v-else>{{ item.result?.stdout || item.result?.stderr || 'no output' }}</pre>
              </li>
            </ol>
          </div>
        </section>

        <section class="panel command">
          <h3>Agent Command</h3>
          <label>
            Command
            <textarea v-model="command" rows="4" />
          </label>
          <button :disabled="loading || !selectedSession?.stage" @click="runCommand">Run In Stage</button>
          <div v-if="commandResult" class="terminal">
            <p>exit {{ commandResult.exit_code ?? 'unknown' }}</p>
            <pre>{{ commandResult.stdout }}</pre>
            <pre v-if="commandResult.stderr">{{ commandResult.stderr }}</pre>
          </div>
        </section>

        <section class="panel activity">
          <h3>Activity</h3>
          <ol>
            <li v-for="event in events" :key="event.id">
              <time>{{ new Date(event.created_at).toLocaleTimeString() }}</time>
              <span>{{ event.kind }}</span>
              <p>{{ event.message }}</p>
            </li>
          </ol>
        </section>
      </div>
    </section>

    <section v-else class="workspace">
      <header class="topbar">
        <div>
          <p class="eyebrow">Administration</p>
          <h2>Operations Overview</h2>
        </div>
        <div class="actions">
          <button :disabled="loading" @click="refreshAdmin">Refresh</button>
        </div>
      </header>

      <p v-if="error" class="error">{{ error }}</p>

      <div class="grid admin-grid">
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
              <span>Tunnel</span>
              <span>Stage</span>
              <span>Updated</span>
            </div>
            <div v-for="session in sessions" :key="session.id" class="table-row">
              <span>{{ session.name }}</span>
              <span>{{ session.status }}</span>
              <span>{{ session.tunnel?.status ?? 'none' }}</span>
              <span>{{ session.stage?.status ?? 'none' }}</span>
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
