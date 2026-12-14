-- Mutual TLS: the SHA-256 of the certificate an agent registered with. Every request
-- of it comes with that certificate, or is refused.
ALTER TABLE agents ADD COLUMN certificate_sha256 BYTEA;
