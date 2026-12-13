-- Schema version 5: whether a contact has a photo, for the contacts list.
--
-- FROZEN once committed (see migrations.rs): never edit this file; append a new step instead.
--
-- 1: the vCard holds an inline raster photo. The sync and every edit set it from the parsed
-- vCard when they store the contact; the list reads this column instead of the vCards, whose
-- photos can weigh hundreds of kilobytes each.
ALTER TABLE contacts ADD COLUMN has_photo INTEGER NOT NULL DEFAULT 0 CHECK (has_photo IN (0, 1));

-- The contacts stored before this version: the vCards are not parsed here, so a PHOTO property
-- anywhere in the text (any case, any group) counts. That may be a link or a note that
-- mentions it: the list then asks for the photo, finds none and keeps the initials. The next
-- sync of a changed contact sets the exact value.
UPDATE contacts SET has_photo = 1 WHERE vcard LIKE '%PHOTO%';
