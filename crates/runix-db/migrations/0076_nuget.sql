-- The NuGet feed: one row per pushed package, never replaced (only shown or hidden). The
-- .nupkg files are in the folder of the server (registry/nuget).
CREATE TABLE nuget (
    file       TEXT PRIMARY KEY,
    name       TEXT NOT NULL,
    body       JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX nuget_name ON nuget (name);
