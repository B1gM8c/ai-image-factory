-- A Canvas account can share its credential and policy with an image profile.
-- Keep the original policy counter and give just the selected video profile its own limit.
CREATE TABLE canvas_video_concurrency_events (
    resource_policy_id UUID NOT NULL,
    resource_policy_revision BIGINT NOT NULL,
    control_version BIGINT NOT NULL CHECK (control_version > 0),
    execution_profile_id UUID NOT NULL REFERENCES provider_execution_profiles(execution_profile_id),
    provider_account_id UUID NOT NULL REFERENCES provider_accounts(provider_account_id),
    desired_max_concurrency INTEGER NOT NULL CHECK (desired_max_concurrency BETWEEN 1 AND 30),
    requested_by TEXT NOT NULL,
    operator_reference TEXT NOT NULL CHECK (
        char_length(operator_reference) BETWEEN 1 AND 256 AND operator_reference !~ '[[:cntrl:]]'),
    created_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (resource_policy_id, resource_policy_revision, control_version),
    FOREIGN KEY (resource_policy_id, resource_policy_revision)
        REFERENCES executor_resource_policies(resource_policy_id, revision)
);

CREATE TRIGGER canvas_video_concurrency_events_immutable
    BEFORE UPDATE OR DELETE ON canvas_video_concurrency_events
    FOR EACH ROW EXECUTE FUNCTION reject_executor_evidence_mutation();
CREATE TRIGGER canvas_video_concurrency_events_no_truncate
    BEFORE TRUNCATE ON canvas_video_concurrency_events
    FOR EACH STATEMENT EXECUTE FUNCTION reject_executor_evidence_mutation();

CREATE VIEW canvas_video_concurrency AS
SELECT DISTINCT ON (resource_policy_id, resource_policy_revision) *
FROM canvas_video_concurrency_events
ORDER BY resource_policy_id, resource_policy_revision, control_version DESC;

CREATE FUNCTION validate_canvas_video_concurrency_event() RETURNS TRIGGER LANGUAGE plpgsql AS $$
DECLARE selected canvas_video_concurrency%ROWTYPE;
BEGIN
    IF NEW.desired_max_concurrency NOT BETWEEN 1 AND 30
       OR (NEW.control_version = 1 AND NEW.desired_max_concurrency <> 20)
       OR btrim(NEW.operator_reference) = '' OR NEW.requested_by <> session_user THEN
        RAISE EXCEPTION 'invalid Canvas video concurrency change';
    END IF;

    -- Same policy lock as canonical allocation; all old holds remain in this policy.
    PERFORM policy.resource_policy_id
    FROM executor_resource_policies policy
    JOIN provider_execution_profiles profile
      ON profile.resource_policy_id = policy.resource_policy_id
     AND profile.resource_policy_revision = policy.revision
     AND profile.provider_account_id = policy.provider_account_id
     AND profile.provider_id = policy.provider_id
    JOIN provider_account_environments environment
      ON environment.provider_account_id = policy.provider_account_id
     AND environment.provider_id = policy.provider_id
    WHERE profile.execution_profile_id = NEW.execution_profile_id
      AND policy.provider_account_id = NEW.provider_account_id
      AND policy.resource_policy_id = NEW.resource_policy_id
      AND policy.revision = NEW.resource_policy_revision
      AND policy.provider_id = 'dreamina-canvas' AND policy.max_concurrency = 1
      AND policy.state = 'enabled' AND profile.state = 'enabled'
      AND profile.operation_id = 'videos.generations'
      AND profile.command_schema = 'dreamina-cli.submit.v1'
      AND profile.adapter_revision = 'dreamina-canvas.remote-task.v1'
      AND profile.operation_descriptor_revision = 'dreamina-canvas/videos.generations/v1'
      AND profile.completion_mode = 'remote_task'
      AND environment.environment_kind = 'dreamina_canvas_home_v1' AND environment.state = 'active'
    FOR UPDATE OF policy;
    IF NOT FOUND THEN RAISE EXCEPTION 'Canvas video concurrency profile binding mismatch'; END IF;

    SELECT * INTO selected FROM canvas_video_concurrency current
    WHERE current.resource_policy_id = NEW.resource_policy_id
      AND current.resource_policy_revision = NEW.resource_policy_revision;
    IF NEW.control_version <> COALESCE(selected.control_version, 0) + 1
       OR (selected.control_version IS NOT NULL AND selected.execution_profile_id <> NEW.execution_profile_id) THEN
        RAISE EXCEPTION 'Canvas video concurrency profile or version changed';
    END IF;
    NEW.created_at := clock_timestamp();
    RETURN NEW;
END;
$$;
CREATE TRIGGER canvas_video_concurrency_events_insert
    BEFORE INSERT ON canvas_video_concurrency_events
    FOR EACH ROW EXECUTE FUNCTION validate_canvas_video_concurrency_event();

CREATE FUNCTION configure_canvas_video_concurrency(
    target_profile UUID, expected_account UUID, expected_policy UUID,
    expected_policy_revision BIGINT, expected_version BIGINT,
    desired INTEGER, operator_reference TEXT
) RETURNS BIGINT LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO canvas_video_concurrency_events (
        resource_policy_id, resource_policy_revision, control_version, execution_profile_id,
        provider_account_id, desired_max_concurrency, requested_by, operator_reference)
    VALUES (expected_policy, expected_policy_revision, expected_version + 1, target_profile,
            expected_account, desired, session_user, operator_reference);
    RETURN expected_version + 1;
END;
$$;

CREATE OR REPLACE FUNCTION executor_profile_max_concurrency(target_profile UUID, fallback INTEGER)
RETURNS INTEGER LANGUAGE SQL STABLE AS $$
    SELECT COALESCE((SELECT config.desired_max_concurrency
                     FROM provider_execution_profiles profile
                     JOIN canvas_video_concurrency config
                       ON config.resource_policy_id = profile.resource_policy_id
                      AND config.resource_policy_revision = profile.resource_policy_revision
                      AND config.execution_profile_id = profile.execution_profile_id
                     WHERE profile.execution_profile_id = target_profile), fallback);
$$;

CREATE OR REPLACE FUNCTION executor_profile_allocated_count(target_profile UUID, policy_id UUID, policy_revision BIGINT)
RETURNS INTEGER LANGUAGE SQL STABLE AS $$
    SELECT CASE
        WHEN config.execution_profile_id IS NULL THEN total.effective_count
        WHEN config.execution_profile_id = target_profile THEN video.held
        ELSE total.effective_count - video.held END
    FROM (SELECT executor_effective_allocated_count(policy_id, policy_revision) AS effective_count) total
    LEFT JOIN canvas_video_concurrency config
      ON config.resource_policy_id = policy_id AND config.resource_policy_revision = policy_revision
    LEFT JOIN LATERAL (
        SELECT count(*)::INTEGER AS held FROM executor_capacity_allocations allocation
        WHERE allocation.resource_policy_id = policy_id
          AND allocation.resource_policy_revision = policy_revision
          AND allocation.execution_profile_id = config.execution_profile_id AND allocation.state = 'held'
    ) video ON config.execution_profile_id IS NOT NULL;
$$;

CREATE OR REPLACE FUNCTION enforce_executor_effective_capacity_limit() RETURNS TRIGGER AS $$
DECLARE policy_id UUID; policy_revision BIGINT; effective_count INTEGER; hard_limit INTEGER;
        video_profile UUID; video_count INTEGER;
BEGIN
    IF TG_TABLE_NAME = 'executor_capacity_allocations' AND TG_OP = 'UPDATE' THEN
        IF NEW.state = OLD.state THEN RETURN NULL; END IF;
    END IF;
    policy_id := NEW.resource_policy_id;
    IF TG_TABLE_NAME = 'executor_resource_policies' THEN policy_revision := NEW.revision;
    ELSE policy_revision := NEW.resource_policy_revision; END IF;
    SELECT policy.max_concurrency INTO hard_limit FROM executor_resource_policies policy
    WHERE policy.resource_policy_id = policy_id AND policy.revision = policy_revision FOR UPDATE;
    effective_count := executor_effective_allocated_count(policy_id, policy_revision);
    SELECT config.execution_profile_id INTO video_profile FROM canvas_video_concurrency config
    WHERE config.resource_policy_id = policy_id AND config.resource_policy_revision = policy_revision;
    IF FOUND THEN
        video_count := executor_profile_allocated_count(video_profile, policy_id, policy_revision);
        IF video_count > 30 THEN RAISE EXCEPTION 'Canvas video exceeds its hard concurrency limit'; END IF;
        effective_count := effective_count - video_count;
    END IF;
    IF effective_count IS NULL OR effective_count < 0 OR effective_count > hard_limit THEN
        RAISE EXCEPTION 'effective executor capacity exceeds its policy limit';
    END IF;
    RETURN NULL;
END;
$$ LANGUAGE plpgsql;
