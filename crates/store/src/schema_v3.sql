-- Schema version 3: bodies dropped by Free space stay dropped until the message is read.
--
-- FROZEN once committed (see migrations.rs): never edit this file; append a new step instead.
--
-- The sync fills in the bodies of headers-only mail the download options want now (they
-- allow more than when it was stored). A body Free space dropped is wanted by the options too
-- (it was downloaded under them), so without a mark the next sync would download it again
-- and undo Free space. 1: dropped by Free space, its body comes back only when it is read;
-- 0: stored by its header by the download options.
ALTER TABLE headers_only ADD COLUMN dropped INTEGER NOT NULL DEFAULT 0 CHECK (dropped IN (0, 1));
