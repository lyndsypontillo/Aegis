ALTER TABLE stages
ADD COLUMN IF NOT EXISTS stage_slot INTEGER,
ADD COLUMN IF NOT EXISTS tap_name TEXT,
ADD COLUMN IF NOT EXISTS host_ip TEXT,
ADD COLUMN IF NOT EXISTS guest_ip TEXT;

CREATE UNIQUE INDEX IF NOT EXISTS idx_stages_active_stage_slot
ON stages(stage_slot)
WHERE stage_slot IS NOT NULL AND status NOT IN ('destroyed', 'failed');
