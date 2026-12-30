-- OIDC identifies a user by the exact issuer and subject. Retain the binding
-- when the client credentials change or the provider is temporarily disabled.
CREATE TABLE oidc_owners (
    issuer TEXT PRIMARY KEY NOT NULL,
    subject TEXT NOT NULL CHECK(length(subject) > 0)
);
