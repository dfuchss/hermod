//! Typed wrappers of the backend commands.

use crate::tauri::call;
use hermod_protocol::AppInfo;

pub(crate) async fn app_info() -> Result<AppInfo, String> {
    call("app_info", ()).await
}
