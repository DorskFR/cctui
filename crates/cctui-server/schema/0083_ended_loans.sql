-- The loans of apps that are over. Pods tell each other of the end over a bus that
-- may lose it, and one that missed it would go on with the loan.
CREATE TABLE IF NOT EXISTS ended_loans (
    loan     uuid        PRIMARY KEY,
    ended_at timestamptz NOT NULL DEFAULT now()
);
