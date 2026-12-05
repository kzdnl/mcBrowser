CREATE TABLE account_vaults (
  user_id uuid PRIMARY KEY REFERENCES account_users(id),
  revision bigint NOT NULL CHECK (revision > 0),
  salt text NOT NULL,
  wrapped text NOT NULL,
  rotation_hash bytea NOT NULL
);
