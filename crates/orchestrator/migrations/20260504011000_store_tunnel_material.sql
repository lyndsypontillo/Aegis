ALTER TABLE connection_tunnels
ADD COLUMN IF NOT EXISTS openvpn_profile TEXT;

ALTER TABLE stages
ADD COLUMN IF NOT EXISTS stage_pid BIGINT;
