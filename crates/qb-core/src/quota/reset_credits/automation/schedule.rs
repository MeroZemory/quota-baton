use super::*;
use futures_util::StreamExt;

const NOTICE: Delta = Delta::minutes(10);
const REDEEM: Delta = Delta::minutes(5);
// Allow one minute for the 10s timer and a slow authenticated details GET.
const LEAD: Delta = Delta::minutes(4);
const MARGIN: Delta = Delta::seconds(30);

fn fingerprint(inv: &ResetCreditInventory, grant: &ResetCreditGrant) -> Result<String, Error> {
    let details = inv.claude.as_ref().and_then(|facts| {
        facts
            .grants
            .iter()
            .find(|g| g.id == grant.id)
            .cloned()
            .map(|mut g| {
                g.percent_used.clear();
                (facts.eligible, &facts.cooldown_until, g)
            })
    });
    let bytes = serde_json::to_vec(&(grant, inv.available_count, &inv.grants, details))
        .map_err(|_| Error::Unknown)?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn tied(inv: &ResetCreditInventory, selected: &ResetCreditGrant, expiry: DateTime<Utc>) -> bool {
    inv.grants.iter().any(|g|g.id!=selected.id && g.status==ResetCreditStatus::Available
        && matches!(&g.expires_at,ResetCreditExpiry::At{at} if DateTime::parse_from_rfc3339(at).is_ok_and(|t|t==expiry)))
}

impl Runtime {
    // A wall-clock correction cannot turn a distant grant into a due one.
    fn steady(&self, time: Time) -> bool {
        #[cfg(test)]
        if time.fixed.is_some() {
            return true;
        }
        let mut sample = self.clock.lock().unwrap_or_else(|e| e.into_inner());
        let wall = time.now();
        let instant = std::time::Instant::now();
        let ok = sample.is_none_or(|(was, then)| {
            let elapsed = instant.saturating_duration_since(then).as_secs() as i64;
            let delta = wall.signed_duration_since(was).num_seconds();
            delta >= -2 && (delta - elapsed).abs() <= 30
        });
        if sample.is_none() {
            *sample = Some((wall, instant));
        }
        ok
    }
}

impl UsagePoller {
    pub(in crate::quota) async fn run_automation(weak: Weak<Self>) {
        loop {
            let Some(poller) = weak.upgrade() else { return };
            if let Ok(admitted) = poller.reset_credits.admit() {
                // Cancellation of the periodic task cannot drop a submitted POST.
                let _ = crate::boxes::spawn(async move {
                    let _admitted = admitted;
                    poller
                        .automation_tick(Time {
                            verify_server: true,
                            #[cfg(test)]
                            fixed: None,
                        })
                        .await;
                })
                .await;
            }
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    }

    #[cfg(test)]
    pub(crate) async fn test_automation_tick(self: &Arc<Self>, at: DateTime<Utc>) {
        let Ok(_guard) = self.reset_credits.admit() else {
            return;
        };
        self.automation_tick(Time {
            fixed: Some(at),
            verify_server: true,
        })
        .await;
    }

    async fn automation_tick(&self, time: Time) {
        let Ok(_tick) = self.automation.ticking.try_lock() else {
            return;
        };
        if self.store.writes_stopped() || self.automation.failed.load(Ordering::Acquire) {
            return;
        }
        let Ok(book) = self.automation_book().await else {
            self.automation.failed.store(true, Ordering::Release);
            return;
        };
        let now = time.now();
        if book.pending.is_some() {
            // No committed operation can outlive its owning tick here.
            let _ = self
                .edit_automation(move |b| {
                    if let Some(p) = b.pending.take() {
                        b.trip(now, &p.account, Kind::UncertainStop)
                    }
                    Ok(())
                })
                .await;
            return;
        }
        if book.enabled.is_empty() {
            return;
        }
        if !self.automation.steady(time)
            || book.attempted.is_some_and(|t| now + Delta::seconds(2) < t)
            || book.enabled.values().any(|p| {
                p.plan
                    .as_ref()
                    .is_some_and(|v| now + Delta::seconds(2) < v.warned)
            })
        {
            let _ = self
                .edit_automation(move |b| {
                    b.trip(now, "", Kind::ClockStop);
                    Ok(())
                })
                .await;
            *self
                .automation
                .clock
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            return;
        }
        let last_attempt = book.attempted;
        let mut due: Vec<_> = book
            .enabled
            .into_iter()
            .filter(|(_, p)| p.next <= now)
            .collect();
        due.sort_by_key(|(_, p)| (p.plan.is_none(), p.next));
        futures_util::stream::iter(due)
            .for_each_concurrent(4, |(id, slot)| async move {
                // 수동 성공 기록과 예약 정리 사이에 종료됐어도 그 장을 실행 대기로 넘기지 않는다.
                if let Some(plan) = &slot.plan
                    && last_attempt.is_some_and(|at| at >= plan.warned)
                    && self.recover_manual_plan(&id, &slot, plan).await
                {
                    return;
                }
                let result = self.automation_step(&id, &slot, time).await;
                if let Err(err) = result {
                    if err == Error::Busy {
                        return;
                    }
                    let now = time.now();
                    let _ = self
                        .edit_automation(move |b| {
                            if b.pending.as_ref().is_some_and(|p| p.account == id) {
                                b.pending = None;
                                b.trip(now, &id, Kind::UncertainStop);
                            } else if b.matches(&id, &slot) {
                                match err {
                                    Error::Unknown => b.trip(now, &id, Kind::UncertainStop),
                                    Error::Ineligible => {
                                        b.enabled.remove(&id);
                                        b.notice(now, &id, slot.expires, Kind::Changed);
                                    }
                                    Error::Stale => b.skip(&id, now, Kind::Changed),
                                    _ if slot.plan.is_some() => b.skip(&id, now, Kind::Unavailable),
                                    _ => {
                                        let p = b.enabled.get_mut(&id).unwrap();
                                        p.next = now + Delta::minutes(5);
                                        if !b
                                            .events
                                            .iter()
                                            .find(|e| e.account == id)
                                            .is_some_and(|e| e.kind == Kind::Unavailable)
                                        {
                                            b.notice(now, &id, slot.expires, Kind::Unavailable);
                                        }
                                    }
                                }
                            }
                            Ok(())
                        })
                        .await;
                }
            })
            .await;
    }

    async fn recover_manual_plan(&self, id: &str, slot: &Permission, plan: &Plan) -> bool {
        let Some(hash) = slot.once_sha256.as_ref().or(plan.grant_sha256.as_ref()) else {
            return false;
        };
        let Ok(Some(fence)) = self.reset_fence(id, None).await else {
            return false;
        };
        if !matches!(
            fence.outcome,
            ResetCreditOutcome::Reset | ResetCreditOutcome::AlreadyRedeemed
        ) || fence.spent.get(hash) != Some(&plan.expires)
            || format!("{:x}", Sha256::digest(fence.grant.as_bytes())) != *hash
        {
            return false;
        }
        let Ok(account) = self.load(id).await else {
            return false;
        };
        // Claude 다회권은 ID만으로 이전 사용과 새 예약을 구분할 수 없다.
        if account.provider != Provider::Codex
            || binding(&account) != slot.binding
            || fence.identity != account.identity.canonical_key()
        {
            return false;
        }
        let id = id.to_owned();
        let slot = slot.clone();
        let _ = self
            .edit_automation(move |book| {
                if book.matches(&id, &slot) {
                    book.retire_plan(&id);
                }
                Ok(())
            })
            .await;
        true
    }

    async fn automation_step(&self, id: &str, slot: &Permission, time: Time) -> Result<(), Error> {
        // 잠금이나 연속 사용 차단으로 끝난 경우까지 포함해 예약 실행 진입을 센다.
        #[cfg(test)]
        if slot.plan.is_some() {
            self.automation
                .scheduled_steps
                .fetch_add(1, Ordering::Relaxed);
        }
        let entry = self.reset_credits.entry(id)?;
        let mut entry = entry.try_lock().map_err(|_| Error::Busy)?;
        let _process = self.reset_process_lock(id).await?;
        // A change, a competing tick or a manual confirmation may have won.
        let b = self.automation_book().await?;
        if !b.matches(id, slot) {
            return Ok(());
        }
        let expected = self.load(id).await.map_err(|_| Error::Ineligible)?;
        if !allowed(&expected) || binding(&expected) != slot.binding {
            return Err(Error::Ineligible);
        }
        if slot.once_sha256.is_some()
            && slot
                .expires
                .is_none_or(|expiry| expiry - time.now() <= MARGIN)
        {
            return Err(Error::Stale);
        }
        if let Some(plan) = &slot.plan {
            let now = time.now();
            if plan.expires - now <= MARGIN
                || plan.expires - now > REDEEM
                || now - plan.warned < LEAD
            {
                return Err(Error::Stale);
            }
            if b.locked_out(now) || b.pending.is_some() {
                let id = id.to_owned();
                let expected = slot.clone();
                return self
                    .edit_automation(move |b| {
                        if b.matches(&id, &expected) && (b.locked_out(now) || b.pending.is_some()) {
                            b.trip(now, &id, Kind::RapidStop)
                        }
                        Ok(())
                    })
                    .await;
            }
        }
        let fence = self.reset_fence(id, None).await?;
        if fence.as_ref().is_some_and(|f| {
            f.outcome == ResetCreditOutcome::Unknown
                || f.identity != expected.identity.canonical_key()
        }) {
            return Err(Error::Unknown);
        }
        let (account, tokens) = self.reset_credentials(id).await?;
        if !allowed(&account) || !same_confirmation_account(&expected, &account) {
            return Err(Error::Ineligible);
        }
        let inv = self.reset_details_at(&account, &tokens, time).await?;
        let now = time.now();
        let choice = eligibility::select(account.provider, &inv, now);
        if choice.is_some_and(|(g, _)| {
            fence
                .as_ref()
                .is_some_and(|f| f.spent_codex(&account, &g.id))
        }) {
            return Err(Error::Stale);
        }
        if let Some(expected) = &slot.once_sha256 {
            let (grant, expiry) = choice.ok_or(Error::Stale)?;
            if account.provider != Provider::Codex
                || Some(expiry) != slot.expires
                || format!("{:x}", Sha256::digest(grant.id.as_bytes())) != *expected
            {
                return Err(Error::Stale);
            }
        }
        if slot.plan.is_none() {
            let grant_sha256 =
                choice.map(|(g, _)| format!("{:x}", Sha256::digest(g.id.as_bytes())));
            let next = choice
                .map(|(g, expires)| fingerprint(&inv, g).map(|digest| (digest, expires)))
                .transpose()?;
            let id = id.to_owned();
            let slot = slot.clone();
            let empty = inv.available_count == Some(0);
            return self
                .edit_automation(move |b| {
                    if !b.matches(&id, &slot) {
                        return Ok(());
                    }
                    let p = b.enabled.get_mut(&id).unwrap();
                    p.expires = next.as_ref().map(|(_, t)| *t);
                    p.next = now + Delta::minutes(5);
                    if let Some((digest, expires)) = next {
                        let left = expires - now;
                        if left > NOTICE {
                            p.next = p.next.min(expires - NOTICE);
                        } else if left >= REDEEM + LEAD {
                            p.plan = Some(Plan {
                                grant_sha256,
                                digest,
                                expires,
                                warned: now,
                            });
                            p.next = expires - REDEEM;
                            b.notice(now, &id, Some(expires), Kind::Scheduled);
                        } else {
                            b.skip(&id, now, Kind::Changed);
                        }
                    } else if !empty
                        && !b
                            .events
                            .iter()
                            .find(|e| e.account == id)
                            .is_some_and(|e| e.kind == Kind::Unavailable)
                    {
                        b.notice(now, &id, None, Kind::Unavailable);
                    }
                    Ok(())
                })
                .await;
        }
        let plan = slot.plan.as_ref().unwrap();
        let (grant, expires) = choice.ok_or(Error::Stale)?;
        if expires != plan.expires || fingerprint(&inv, grant)? != plan.digest {
            return Err(Error::Stale);
        }
        let snapshot = self.reset_usage_snapshot(&account, &tokens, time).await?;
        let checked = time.now();
        if !eligibility::benefit(account.provider, &inv, grant, &snapshot, expires, checked)
            .map_err(|_| Error::Unavailable)?
            && slot.once_sha256.is_none()
        {
            let id = id.to_owned();
            let slot = slot.clone();
            return self
                .edit_automation(move |b| {
                    if b.matches(&id, &slot) {
                        b.skip(&id, checked, Kind::LowBenefit)
                    }
                    Ok(())
                })
                .await;
        }
        if !same_confirmation_account(
            &account,
            &self.load(id).await.map_err(|_| Error::Unavailable)?,
        ) {
            return Err(Error::Stale);
        }
        let ticket = Ticket {
            slot: slot.clone(),
            time,
            tied: tied(&inv, grant, expires),
        };
        let grant = grant.clone();
        entry.preview = None;
        self.redeem_verified(
            &mut entry,
            Verified {
                account,
                tokens,
                inventory: inv,
                grant,
                valid_until: (checked + Delta::seconds(PREVIEW_SECONDS)).min(expires - MARGIN),
                automatic: Some(ticket),
            },
        )
        .await?;
        Ok(())
    }
}

pub(in crate::quota::reset_credits) struct Ticket {
    pub(in crate::quota::reset_credits) time: Time,
    slot: Permission,
    tied: bool,
}

impl UsagePoller {
    // A second independent check, serialized across accounts and processes.
    // Keep this lock through the first poll of the HTTP request future.
    pub(in crate::quota::reset_credits) async fn authorize_reset_send(
        &self,
        account: &Account,
        auto: Option<&Ticket>,
        deadline: DateTime<Utc>,
    ) -> Result<std::fs::File, Error> {
        let time = auto.map(|t| t.time).unwrap_or_default();
        let steady = auto.is_none() || self.automation.steady(time);
        let expected = auto.map(|t| t.slot.clone());
        let store = self.store.clone();
        let account = account.clone();
        let id = account.id.clone();
        let owner = self.automation.owner;
        let failed = self.automation.failed.load(Ordering::Acquire);
        crate::boxes::spawn_blocking(move || {
            if expected.is_none() {
                return Book::manual_guard(store.home(), deadline, || store.writes_stopped());
            }
            Book::transact(store.home(), |b| {
                let current = store.load(&id).map_err(|_| Error::Ineligible)?;
                if !allowed(&current) || !same_confirmation_account(&current, &account) {
                    return Err(Error::Ineligible);
                }
                let now = time.now();
                if now >= deadline || store.writes_stopped() {
                    return Err(Error::Stale);
                }
                if let Some(slot) = expected {
                    let plan = slot.plan.as_ref().ok_or(Error::Stale)?;
                    if failed || !b.matches(&id, &slot) || b.warning.is_some() {
                        return Err(Error::Stale);
                    }
                    if !steady || now < plan.warned {
                        b.trip(now, &id, Kind::ClockStop);
                        return Err(Error::Stale);
                    }
                    if plan.expires - now > REDEEM
                        || plan.expires - now <= MARGIN
                        || now - plan.warned < LEAD
                    {
                        return Err(Error::Stale);
                    }
                    if b.locked_out(now) || b.pending.is_some() {
                        b.trip(now, &id, Kind::RapidStop);
                        return Err(Error::Stale);
                    }
                    if slot.once_sha256.is_some() {
                        // 전송 전에 한 번의 승인부터 소진한다. 실패해도 다른 장을 시도하지 않는다.
                        b.enabled.remove(&id);
                    } else {
                        let p = b.enabled.get_mut(&id).unwrap();
                        p.plan = None;
                        p.next = plan.expires;
                    }
                    b.pending = Some(Pending {
                        owner,
                        account: id,
                        expires: plan.expires,
                    });
                }
                b.attempted = Some(now);
                Ok(())
            })
            .map(|(_, lock)| lock)
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }

    // 수동으로 같은 장을 썼다면 그 예약만 끝낸다. 한 시간 연속 사용 차단은 남긴다.
    // 자동화 장부 오류로 이미 성공한 수동 사용의 결과를 뒤집거나 재전송하지 않는다.
    pub(in crate::quota::reset_credits) async fn finish_manual_plan(
        &self,
        account: &Account,
        inventory: &ResetCreditInventory,
        grant: &ResetCreditGrant,
    ) {
        let ResetCreditExpiry::At { at } = &grant.expires_at else {
            return;
        };
        let Ok(expires) = at.parse::<DateTime<Utc>>() else {
            return;
        };
        let id = account.id.clone();
        let key = binding(account);
        let hash = format!("{:x}", Sha256::digest(grant.id.as_bytes()));
        let digest = fingerprint(inventory, grant).ok();
        let _ = self
            .edit_automation(move |book| {
                let Some(slot) = book.enabled.get(&id) else {
                    return Ok(());
                };
                if slot.binding != key || slot.expires != Some(expires) || key.is_empty() {
                    return Ok(());
                }
                if let Some(once) = &slot.once_sha256 {
                    if *once != hash {
                        return Ok(());
                    }
                } else if !slot.plan.as_ref().is_some_and(|p| {
                    p.expires == expires
                        && p.grant_sha256
                            .as_ref()
                            .map_or_else(|| Some(&p.digest) == digest.as_ref(), |id| *id == hash)
                }) {
                    return Ok(());
                }
                book.retire_plan(&id);
                Ok(())
            })
            .await;
    }

    pub(in crate::quota::reset_credits) async fn finish_automatic(
        &self,
        id: &str,
        ticket: &Ticket,
        outcome: ResetCreditOutcome,
    ) -> Result<(), Error> {
        let now = ticket.time.now();
        let id = id.to_owned();
        let owner = self.automation.owner;
        let tied = ticket.tied;
        self.edit_automation(move |b| {
            let p = b.pending.take().ok_or(Error::Unknown)?;
            if p.owner != owner || p.account != id || outcome == ResetCreditOutcome::Unknown {
                b.trip(now, &id, Kind::UncertainStop);
            } else {
                let used = outcome == ResetCreditOutcome::Reset;
                b.notice(
                    now,
                    &id,
                    Some(p.expires),
                    if used { Kind::Used } else { Kind::NotApplied },
                );
                if used && tied {
                    b.trip(now, &id, Kind::RapidStop)
                }
            }
            Ok(())
        })
        .await
    }
}
