CREATE TABLE IF NOT EXISTS vmotter.admin_password (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    password_hash text
);

INSERT INTO vmotter.admin_password (id) VALUES (true) ON CONFLICT (id) DO NOTHING;
