//! Property: the accounts file text parses back to exactly the accounts it was rendered from,
//! sorted by name, whatever text the fields hold.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use tear_pbt::prelude::*;
use whatsup_store::{Access, Account, AccountKind, parse_accounts, render_accounts};

/// One account with arbitrary text in every field, so escaping is exercised.
#[derive(Clone, Debug, Arbitrary)]
struct GenAccount {
    #[arbitrary(with = gens::string().max_len(16))]
    name: String,
    #[arbitrary(with = gens::constant_from([0u8, 1u8]))]
    kind: u8,
    #[arbitrary(with = gens::string().max_len(24))]
    url: String,
    #[arbitrary(with = gens::string().max_len(24))]
    username: String,
    #[arbitrary(with = gens::constant_from([0u8, 1u8]))]
    access: u8,
    #[arbitrary(with = gens::string().max_len(24))]
    secret: String,
}

impl GenAccount {
    fn account(&self) -> Account {
        Account {
            name: self.name.clone(),
            kind: match self.kind {
                0 => AccountKind::Google,
                _ => AccountKind::Caldav,
            },
            url: self.url.clone(),
            username: self.username.clone(),
            access: match self.access {
                0 => Access::ReadOnly,
                _ => Access::Modify,
            },
            secret: self.secret.clone(),
        }
    }
}

#[test]
fn the_rendered_accounts_parse_back_sorted_by_name() {
    property(
        gens::vec(<GenAccount as Arbitrary>::arbitrary(), 0..=6),
        |_cx, generated| {
            // The file refuses two accounts of one name, so a round trip needs distinct names.
            let mut accounts: Vec<Account> = Vec::new();
            for item in generated {
                let account = item.account();
                if !accounts.iter().any(|kept| kept.name == account.name) {
                    accounts.push(account);
                }
            }
            let mut sorted = accounts.clone();
            sorted.sort_by(|left, right| left.name.cmp(&right.name));

            let text = render_accounts(&accounts);
            assert_eq!(parse_accounts(&text).unwrap(), sorted);
            assert_eq!(
                render_accounts(&sorted),
                text,
                "rendering is not deterministic"
            );
        },
    )
    .failure_dir("none")
    .check();
}
