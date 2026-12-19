UPDATE relay_sessions SET reason = 'failed_before' WHERE reason = 'failed_with_several';
ALTER TABLE relay_sessions
    DROP CONSTRAINT relay_sessions_reason_check,
    ADD CONSTRAINT relay_sessions_reason_check
        CHECK (reason IN ('always', 'new_port', 'failed_before'));
DROP TABLE relay_failures;
