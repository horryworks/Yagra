// SPDX-License-Identifier: AGPL-3.0-only
//! `Debug` for a type that carries a plaintext secret.

/// Write `Debug` for a struct so that `{:?}` prints `<redacted>` in place of the named secrets.
///
/// Every field has to be listed on one side or the other: the struct is destructured whole, so a
/// field added later does not compile until somebody says whether it is a secret.
///
/// ```
/// struct Login { user: String, password: String }
/// yagra_common::redacted_debug!(Login { hide: [password], show: [user] });
/// let login = Login { user: "ops".into(), password: "hunter2".into() };
/// assert_eq!(format!("{login:?}"), r#"Login { user: "ops", password: "<redacted>" }"#);
/// ```
#[macro_export]
macro_rules! redacted_debug {
    ($ty:ident { hide: [$($hide:ident),+ $(,)?], show: [$($show:ident),* $(,)?] $(,)? }) => {
        impl ::std::fmt::Debug for $ty {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                let Self { $($show,)* $($hide: _,)+ } = self;
                f.debug_struct(stringify!($ty))
                    $(.field(stringify!($show), $show))*
                    $(.field(stringify!($hide), &"<redacted>"))+
                    .finish()
            }
        }
    };
}
