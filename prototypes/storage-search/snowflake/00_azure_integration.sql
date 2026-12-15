-- Admin once, BEFORE 00_install. Replace account, tenant and owner role.
-- Use a dedicated private container. No access to the serving account.
CREATE STORAGE INTEGRATION MAIL_UNLOAD_INT
  TYPE=EXTERNAL_STAGE
  STORAGE_PROVIDER='AZURE'
  ENABLED=TRUE
  AZURE_TENANT_ID='<entra-tenant-guid>'
  STORAGE_ALLOWED_LOCATIONS=('azure://<unload-account>.blob.core.windows.net/mail-unload/out/');
DESC STORAGE INTEGRATION MAIL_UNLOAD_INT;
-- Complete Entra consent and Azure data-plane RBAC before testing the stage.
GRANT USAGE ON INTEGRATION MAIL_UNLOAD_INT TO ROLE MAIL_INDEX_OWNER;
