CREATE TABLE archive_blobs (
    owner uuid NOT NULL REFERENCES account_users(id),
    digest text NOT NULL,
    size_bytes integer NOT NULL CHECK (size_bytes BETWEEN 28 AND 4194332),
    PRIMARY KEY (owner, digest)
);
CREATE TABLE archive_profiles (
    owner uuid NOT NULL REFERENCES account_users(id),
    profile uuid NOT NULL,
    head uuid,
    holder uuid REFERENCES device_sessions(id),
    fence bigint NOT NULL DEFAULT 0,
    lease_until timestamptz NOT NULL DEFAULT '-infinity',
    PRIMARY KEY (owner, profile)
);
CREATE TABLE archive_revisions (
    owner uuid NOT NULL,
    profile uuid NOT NULL,
    id uuid NOT NULL,
    base uuid,
    device uuid NOT NULL REFERENCES device_sessions(id),
    created_at timestamptz NOT NULL DEFAULT now(),
    conflict boolean NOT NULL,
    deleted boolean NOT NULL,
    chunks text[] NOT NULL,
    PRIMARY KEY (owner, profile, id),
    FOREIGN KEY (owner, profile) REFERENCES archive_profiles(owner, profile),
    FOREIGN KEY (owner, profile, base) REFERENCES archive_revisions(owner, profile, id)
);
ALTER TABLE archive_profiles ADD FOREIGN KEY (owner, profile, head)
    REFERENCES archive_revisions(owner, profile, id);
