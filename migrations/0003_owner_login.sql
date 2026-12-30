-- Existing owner sessions were issued by password login. An OIDC session
-- records the configured issuer/client/subject binding it was issued for.
ALTER TABLE sessions ADD COLUMN oidc_binding TEXT;
