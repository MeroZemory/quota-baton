use super::*;
impl UsagePoller {
    pub(crate) async fn prepare_takeover_reset_credits(
        &self,
    ) -> reset::takeover::TakeoverResetCreditsGuard<'_> {
        self.reset_credits.prepare_takeover().await
    }
}
