//! In-memory projection of the same SDK traversal as the owner's group directory.

use super::{Evidence, TelegramClient, supergroup_id};
use crate::error::Error;
use crate::telegram::client::ListCoverage;
use crate::telegram::client::sdk_groups::GroupEntry;
use grammers_client::peer::Peer;
use grammers_client::tl::enums::Chat;

impl TelegramClient {
    /// Read permitted supergroups from the account's ordinary joined list.
    /// The caller verifies fresh consent and charges each SDK request.
    ///
    /// # Errors
    /// Invalid targets, authorization, flood and admission failures fail closed.
    pub async fn joined_group_memberships<F: Future<Output = Result<(), Error>>>(
        &self,
        ids: &[i64],
        admit: impl FnMut() -> F,
    ) -> Result<Vec<Evidence>, Error> {
        self.joined_group_memberships_with_coverage(ids, admit)
            .await
            .map(|(rows, _)| rows)
    }

    /// Project the joined list and return non-identifying stop evidence.
    /// A partial list can establish a positive match but cannot prove absence.
    ///
    /// # Errors
    /// Same validation and shared failures as [`Self::joined_group_memberships`].
    pub async fn joined_group_memberships_with_coverage<F: Future<Output = Result<(), Error>>>(
        &self,
        ids: &[i64],
        admit: impl FnMut() -> F,
    ) -> Result<(Vec<Evidence>, ListCoverage), Error> {
        if !(1..=20).contains(&ids.len())
            || ids.iter().enumerate().any(|(i, id)| ids[..i].contains(id))
        {
            return Err(Error::InvalidInput("Invalid joined group selection".into()));
        }
        let peers = ids
            .iter()
            .map(|&id| supergroup_id(id, None))
            .collect::<Result<Vec<_>, _>>()?;
        let mut observed = vec![None; ids.len()];
        let mut indirect = vec![false; ids.len()];
        let coverage = self
            .walk_group_list(admit, |entry| {
                let id = match entry {
                    GroupEntry::Listed(d) => d.peer_id(),
                    GroupEntry::Indirect(id) | GroupEntry::Ambiguous(id) => id,
                };
                let Some(index) = peers.iter().position(|p| *p == id) else {
                    return;
                };
                let dialog = match entry {
                    GroupEntry::Listed(d) => d,
                    GroupEntry::Indirect(_) => {
                        indirect[index] = true;
                        return;
                    }
                    GroupEntry::Ambiguous(_) => {
                        observed[index] = Some(Evidence::Inconclusive);
                        return;
                    }
                };
                let evidence = match dialog.peer() {
                    p if Self::in_joined_group_list(p) => Evidence::Member,
                    Peer::Group(g)
                        if matches!(&g.raw, Chat::Channel(c)
                    if c.megagroup && !c.min && !c.broadcast && !c.monoforum && c.left) =>
                    {
                        Evidence::NotMember
                    }
                    _ => Evidence::Inconclusive,
                };
                observed[index] = Some(match observed[index] {
                    Some(other) if other != evidence => Evidence::Inconclusive,
                    _ => evidence,
                });
            })
            .await?;
        let rows = observed
            .into_iter()
            .zip(indirect)
            .map(|(row, hint)| match row {
                Some(Evidence::Member) => Evidence::Member,
                Some(Evidence::NotMember) if coverage.complete => Evidence::NotMember,
                None if coverage.complete && !hint => Evidence::NotMember,
                _ => Evidence::Inconclusive,
            })
            .collect();
        Ok((rows, coverage))
    }
}
