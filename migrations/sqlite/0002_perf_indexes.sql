-- Hot-path covering partial indexes for public gallery, owner library, and worker job claiming.

CREATE INDEX idx_images_public_active_created
    ON images (visibility, state, created_at DESC, id DESC)
    WHERE state = 'active' AND visibility = 'public';

CREATE INDEX idx_images_owner_not_deleted_created
    ON images (owner_id, created_at DESC, id DESC)
    WHERE state != 'deleted';

CREATE INDEX idx_jobs_claimable
    ON jobs (run_after ASC, id ASC)
    WHERE state = 'queued';
