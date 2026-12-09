CREATE TABLE IF NOT EXISTS vmotter.worker_cpu_allocation (
    worker text PRIMARY KEY,
    percent smallint NOT NULL CHECK (percent BETWEEN 100 AND 200)
);
