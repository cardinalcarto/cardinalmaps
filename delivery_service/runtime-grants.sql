-- Run with psql as the schema owner after migrations, in a dedicated
-- database. Provision the login separately. It must not own the database
-- or schema or inherit the migration role. See README.md.
BEGIN;
GRANT USAGE ON SCHEMA public TO :"runtime_role";
GRANT SELECT (version, checksum, success) ON public._sqlx_migrations TO :"runtime_role";
GRANT SELECT, INSERT ON public.maps, public.members, public.invites, public.requests,
    public.events, public.operations, public.payloads, public.reports,
    public.nonces, public.delivery_daily_usage TO :"runtime_role";
GRANT UPDATE (head, closed) ON public.maps TO :"runtime_role";
GRANT UPDATE (role, admitted, removed, leaving) ON public.members TO :"runtime_role";
GRANT UPDATE (revoked, verifier) ON public.invites TO :"runtime_role";
GRANT UPDATE (state, admitted, package, proof) ON public.requests TO :"runtime_role";
GRANT UPDATE (fields, body, welcome, snapshot) ON public.events TO :"runtime_role";
GRANT UPDATE (body, next_attempt, retry_seconds, deleting) ON public.payloads TO :"runtime_role";
GRANT UPDATE (submission, received, next_attempt, retry_seconds) ON public.reports TO :"runtime_role";
GRANT UPDATE (expires) ON public.nonces TO :"runtime_role";
GRANT UPDATE (maps, uploads, reports) ON public.delivery_daily_usage TO :"runtime_role";
GRANT DELETE ON public.payloads, public.reports, public.nonces, public.delivery_daily_usage TO :"runtime_role";
COMMIT;
