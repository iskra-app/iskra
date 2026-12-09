use iskra_x_core::messages::{EventId, MessageRef, RelayEventId};

use super::{application, *};

const MAX_ATTEMPTS: u8 = 5;
const MAX_DELAY_MS: i64 = 20_000;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Schedule {
    Ready,
    Deferred,
    Exhausted,
}

pub(crate) fn migrate_retry(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS native_group_retries (
            room BLOB NOT NULL,
            nonce BLOB NOT NULL,
            attempts INTEGER NOT NULL CHECK(attempts BETWEEN 1 AND 5),
            next_ms INTEGER NOT NULL CHECK(next_ms>=0),
            PRIMARY KEY(room,nonce),
            FOREIGN KEY(room,nonce) REFERENCES native_group_app_outbox(room,nonce) ON DELETE CASCADE
         ) STRICT;",
    )?;
    Ok(())
}

fn delay_ms(relay: RelayEventId, attempts: u8) -> i64 {
    // The carrier ID is independently generated. Bind jitter to it and the
    // attempt so a restart never reshuffles the retry schedule.
    let jitter = i64::from(relay.0[usize::from(attempts - 1)]);
    500 * (1_i64 << (attempts - 1)) + jitter
}

impl GroupStore<'_> {
    pub(crate) fn application_schedule(
        &self,
        room: ConversationId,
        relay: RelayEventId,
        now_ms: i64,
    ) -> Result<Schedule> {
        let previous = self
            .db
            .query_row(
                "SELECT retry.attempts,retry.next_ms FROM native_group_retries AS retry
             JOIN native_group_app_outbox AS item USING(room,nonce)
             WHERE item.room=?1 AND item.relay_event=?2 AND item.status=0",
                params![&room.0[..], &relay.0[..]],
                |row| Ok((row.get::<_, u8>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?;
        Ok(match previous {
            Some((attempts, _)) if attempts >= MAX_ATTEMPTS => Schedule::Exhausted,
            Some((_, next)) if next > now_ms && next <= now_ms.saturating_add(MAX_DELAY_MS) => {
                Schedule::Deferred
            }
            _ => Schedule::Ready,
        })
    }

    pub(crate) fn note_application_failure(
        &mut self,
        room: ConversationId,
        relay: RelayEventId,
        now_ms: i64,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let epoch = row(&tx, room)?.active()?.epoch();
        let pending = tx.query_row(
            "SELECT item.nonce,item.message,item.displays_status,COALESCE(retry.attempts,0)
             FROM native_group_app_outbox item LEFT JOIN native_group_retries retry USING(room,nonce)
             WHERE item.room=?1 AND item.relay_event=?2 AND item.status=0 AND item.epoch=?3",
            params![&room.0[..], &relay.0[..], epoch_value(epoch)?],
            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?,
                row.get::<_, bool>(2)?, row.get::<_, u8>(3)?)),
        ).optional()?;
        let Some((nonce, message, displays_status, prior)) = pending else {
            return Ok(());
        };
        if prior >= MAX_ATTEMPTS {
            return Ok(());
        }
        let attempts = prior + 1;
        let next_ms = now_ms.saturating_add(delay_ms(relay, attempts));
        tx.execute(
            "INSERT INTO native_group_retries VALUES(?1,?2,?3,?4)
             ON CONFLICT(room,nonce) DO UPDATE SET attempts=excluded.attempts,next_ms=excluded.next_ms",
            params![&room.0[..], &nonce, attempts, next_ms],
        )?;
        if displays_status && attempts == MAX_ATTEMPTS {
            let (author, mut projection) = application::load_projection(&tx, room)?;
            let event = EventId(message.try_into().map_err(|_| SdkError::Storage)?);
            if projection.fail_outbox(MessageRef { author, event }, relay) {
                application::persist_projection(&tx, room, &projection)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn retry_application(
        &mut self,
        room: ConversationId,
        actor: TrustedLeaf<'_>,
        message: EventId,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::direct::require_contact(&tx, room)?;
        let active = row(&tx, room)?.active()?;
        active.validate_local(actor).map_err(map_mls)?;
        let (nonce, relay) = tx
            .query_row(
                "SELECT item.nonce,item.relay_event FROM native_group_app_outbox AS item
             JOIN native_group_retries AS retry USING(room,nonce)
             WHERE item.room=?1 AND item.message=?2 AND item.epoch=?3
             AND item.status=0 AND item.displays_status=1 AND retry.attempts=?4",
                params![
                    &room.0[..],
                    &message.0[..],
                    epoch_value(active.epoch())?,
                    MAX_ATTEMPTS
                ],
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )
            .optional()?
            .ok_or(SdkError::Policy)?;
        let relay = RelayEventId(relay.try_into().map_err(|_| SdkError::Storage)?);
        let (author, mut projection) = application::load_projection(&tx, room)?;
        if !projection.retry_outbox(
            MessageRef {
                author,
                event: message,
            },
            relay,
        ) {
            return Err(SdkError::Policy);
        }
        application::persist_projection(&tx, room, &projection)?;
        tx.execute(
            "DELETE FROM native_group_retries WHERE room=?1 AND nonce=?2",
            params![&room.0[..], nonce],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn retryable_messages(
        &self,
        room: ConversationId,
    ) -> Result<std::collections::BTreeSet<EventId>> {
        let current = row(self.db, room)?;
        if current.conflict || current.removed.is_some() {
            return Ok(Default::default());
        }
        let mut query = self.db.prepare(
            "SELECT item.message FROM native_group_app_outbox AS item
             JOIN native_group_retries AS retry USING(room,nonce)
             WHERE item.room=?1 AND item.epoch=?2 AND item.status=0
             AND item.displays_status=1 AND retry.attempts=?3",
        )?;
        let rows = query.query_map(
            params![&room.0[..], epoch_value(current.epoch)?, MAX_ATTEMPTS],
            |row| row.get::<_, Vec<u8>>(0),
        )?;
        rows.map(|row| Ok(EventId(row?.try_into().map_err(|_| SdkError::Storage)?)))
            .collect()
    }

    pub(crate) fn pending_count(&self, room: ConversationId) -> Result<i64> {
        Ok(self.db.query_row(
            "SELECT count(*) FROM native_group_app_outbox AS item
             LEFT JOIN native_group_retries AS retry USING(room,nonce)
             WHERE item.room=?1 AND item.status=0 AND COALESCE(retry.attempts,0)<?2",
            params![&room.0[..], MAX_ATTEMPTS],
            |row| row.get(0),
        )?)
    }
}
