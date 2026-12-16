-- Admin once, BEFORE 00_install. Replace account, tenant and owner role.
-- MAIL_INDEX_OWNER must already exist. Select one connectivity option.
-- A. Business Critical or higher, ACCOUNTADMIN, before creating integration:
-- SELECT SYSTEM$PROVISION_PRIVATELINK_ENDPOINT(
--   '/subscriptions/<subscription>/resourceGroups/<group>/providers/Microsoft.Storage/storageAccounts/<unload-account>',
--   '<unload-account>.blob.core.windows.net', 'blob');
-- Approve in Azure, then verify APPROVED via SELECT SYSTEM$GET_PRIVATELINK_ENDPOINTS_INFO();
-- B. Otherwise use SELECT SYSTEM$GET_SNOWFLAKE_PLATFORM_INFO(); and allow
-- only approved Snowflake VNet subnets at the unload account firewall.
-- Use a dedicated private container. No access to the serving account.
CREATE STORAGE INTEGRATION MAIL_UNLOAD_INT
  TYPE=EXTERNAL_STAGE
  STORAGE_PROVIDER='AZURE'
  ENABLED=TRUE
  -- USE_PRIVATELINK_ENDPOINT=TRUE  -- uncomment for A only
  AZURE_TENANT_ID='<entra-tenant-guid>'
  STORAGE_ALLOWED_LOCATIONS=('azure://<unload-account>.blob.core.windows.net/mail-unload/out/');
DESC STORAGE INTEGRATION MAIL_UNLOAD_INT;
-- Complete Entra consent and Azure data-plane RBAC before testing the stage.
GRANT USAGE ON INTEGRATION MAIL_UNLOAD_INT TO ROLE MAIL_INDEX_OWNER;
