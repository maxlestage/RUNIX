-- A temporary secret: given to no job from then on (seconds since 1970), and removed.
ALTER TABLE secrets ADD COLUMN expires_at BIGINT;
