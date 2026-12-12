CREATE TABLE profile_vaults (
    user_id uuid NOT NULL REFERENCES account_vaults(user_id) ON DELETE CASCADE,
    profile_id uuid NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    sealed bytea NOT NULL CHECK (octet_length(sealed) BETWEEN 28 AND 524288),
    PRIMARY KEY (user_id, profile_id)
);
