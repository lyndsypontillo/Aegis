CREATE TABLE IF NOT EXISTS agent_conversation_messages (
    id UUID PRIMARY KEY,
    session_id UUID NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    role TEXT NOT NULL CHECK (role IN ('user', 'assistant', 'system')),
    content TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_agent_conversation_messages_session_created_at
    ON agent_conversation_messages(session_id, created_at);

CREATE TABLE IF NOT EXISTS interactive_sessions (
    id UUID PRIMARY KEY,
    session_id UUID NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    shim_session_id UUID NOT NULL,
    command TEXT NOT NULL,
    purpose TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    closed_at TIMESTAMPTZ
);

CREATE INDEX IF NOT EXISTS idx_interactive_sessions_session_status
    ON interactive_sessions(session_id, status);

CREATE TABLE IF NOT EXISTS interactive_transcript_chunks (
    id UUID PRIMARY KEY,
    interactive_session_id UUID NOT NULL REFERENCES interactive_sessions(id) ON DELETE CASCADE,
    cursor BIGINT NOT NULL,
    stream TEXT NOT NULL,
    data TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    UNIQUE (interactive_session_id, cursor)
);

CREATE INDEX IF NOT EXISTS idx_interactive_transcript_chunks_session_cursor
    ON interactive_transcript_chunks(interactive_session_id, cursor);
