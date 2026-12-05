CREATE TABLE account_users (
  id uuid PRIMARY KEY,
  email text UNIQUE NOT NULL
);
CREATE TABLE email_challenges (
  email text PRIMARY KEY,
  challenge_id uuid UNIQUE NOT NULL,
  code_mac bytea NOT NULL,
  attempts integer NOT NULL DEFAULT 0,
  sent_at timestamptz NOT NULL DEFAULT now(),
  expires_at timestamptz NOT NULL DEFAULT now() + interval '10 minutes'
);
CREATE TABLE device_sessions (
  id uuid PRIMARY KEY,
  user_id uuid NOT NULL REFERENCES account_users(id),
  label text NOT NULL,
  refresh_hash bytea UNIQUE NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  last_used timestamptz NOT NULL DEFAULT now(),
  expires_at timestamptz NOT NULL DEFAULT now() + interval '30 days',
  revoked_at timestamptz
);
CREATE INDEX device_sessions_owner ON device_sessions(user_id);
