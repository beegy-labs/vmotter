ALTER TABLE vmotter.observation_registration
    DROP CONSTRAINT IF EXISTS observation_registration_role_check;

ALTER TABLE vmotter.observation_registration
    ADD CONSTRAINT observation_registration_role_check
        CHECK (role IN ('node','monitor','master','edge'));
