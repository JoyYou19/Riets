mod bootstrap;
mod permission;
pub mod principal;
mod roles;
mod token;
pub mod users;

use std::io;

use argon2::{Argon2, PasswordHasher};
pub use bootstrap::default_policy;
use core_protocol::errors::CorelamoError;
use core_storage::binary_store::BinaryDocumentStore;
pub use permission::Permission;
pub use principal::{Principal, UserId};
use rand::{rngs::SysRng, TryRng};
pub use roles::PolicyStore;
pub use token::{Token, TokenStore};
pub use users::UserDatabase;

use crate::users::ListUsers;

pub const SUPERUSER: &str = "corelamo";
pub const MIN_PASSWORD_LEN: usize = 8;
pub fn generate_password() -> Result<String, CorelamoError> {
    let mut bytes = [0u8; 16];
    SysRng
        .try_fill_bytes(&mut bytes)
        .map_err(|e| CorelamoError::Internal(format!("generating a password: {e}")))?;
    Ok(hex::encode(bytes))
}
pub fn hash_password(password: &str) -> Result<String, CorelamoError> {
    if password.chars().count() < MIN_PASSWORD_LEN {
        return Err(CorelamoError::InvalidData(format!(
            "password must be at least {MIN_PASSWORD_LEN} characters"
        )));
    }
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|hash| hash.to_string())
        .map_err(|error| CorelamoError::Internal(format!("password hashing failed: {error}")))
}
pub struct AuthService {
    policy: PolicyStore,
    tokens: TokenStore,
    users: UserDatabase<BinaryDocumentStore>,
}

impl AuthService {
    pub const fn new(
        policy: PolicyStore,
        tokens: TokenStore,
        users: UserDatabase<BinaryDocumentStore>,
    ) -> Self {
        Self {
            policy,
            tokens,
            users,
        }
    }
    pub fn bootstrap(
        mut users: UserDatabase<BinaryDocumentStore>,
    ) -> Result<(Self, Option<String>), CorelamoError> {
        let created = if users.is_empty() {
            let password = generate_password()?;
            users
                .add_user(SUPERUSER, &hash_password(&password)?, &["admin".to_owned()])
                .map_err(|e| CorelamoError::Internal(format!("creating '{SUPERUSER}': {e}")))?;
            Some(password)
        } else {
            None
        };
        Ok((
            Self::new(default_policy(), TokenStore::new(), users),
            created,
        ))
    }
    pub fn set_initial_password(&mut self, password: &str) -> Result<(), CorelamoError> {
        let hash = hash_password(password)?;
        self.users
            .add_user(SUPERUSER, &hash, &["admin".to_owned()])
            .map_err(|error| {
                CorelamoError::Internal(format!("setting the password of '{SUPERUSER}': {error}"))
            })
    }
    pub fn create_user(
        &mut self,
        requester: &Principal,
        username: &str,
        password_hash: &String,
        roles: &[String],
    ) -> Result<(), CorelamoError> {
        self.check(requester, &Permission::CreateUser)?;
        if username.trim().is_empty() {
            return Err(CorelamoError::InvalidData(
                "the username is empty".to_owned(),
            ));
        }
        if self.users.user_exists(username) {
            return Err(CorelamoError::AlreadyExists(format!(
                "user '{username}' already exists"
            )));
        }
        if let Some(bad) = roles.iter().find(|r| !self.policy.has_role(r)) {
            return Err(CorelamoError::InvalidData(format!("unknown role '{bad}'")));
        }
        self.users
            .add_user(username, password_hash, roles)
            .map_err(|e| {
                CorelamoError::Internal(format!("failed to create user '{username}': {e}"))
            })?;

        Ok(())
    }
    pub fn delete_user(
        &mut self,
        requester: &Principal,
        username: &str,
    ) -> Result<(), CorelamoError> {
        self.check(requester, &Permission::DeleteUser)?;
        if username == SUPERUSER {
            Err(CorelamoError::NotFound(
                "superuser cannot be deleted".to_owned(),
            ))
        } else if self.users.remove_user(username) && username != SUPERUSER {
            self.tokens.revoke_user(username);
            Ok(())
        } else {
            Err(CorelamoError::NotFound(format!(
                "user '{username}' not found"
            )))
        }
    }
    pub fn update_user_password(
        &mut self,
        requester: &Principal,
        username: &str,
        new_hashed: &String,
    ) -> Result<(), CorelamoError> {
        let is_self = requester.id.0 == username;
        if !is_self {
            self.check(requester, &Permission::UpdatePwd)?;
        }
        if self.users.update_password(username, new_hashed) {
            self.tokens.revoke_user(username);
            Ok(())
        } else {
            Err(CorelamoError::NotFound(format!(
                "user '{username}' not found"
            )))
        }
    }
    pub fn update_user_roles(
        &mut self,
        requester: &Principal,
        username: &str,
        new_roles: &[String],
    ) -> Result<(), CorelamoError> {
        self.check(requester, &Permission::UpdateRole)?;
        if let Some(unknown_role) = new_roles.iter().find(|role| !self.policy.has_role(role)) {
            return Err(CorelamoError::InvalidData(format!(
                "unknown role '{unknown_role}'"
            )));
        }
        // the one account that always has to be able to manage the server
        if username == SUPERUSER && !new_roles.iter().any(|role| role == "admin") {
            return Err(CorelamoError::InvalidData(format!(
                "'{SUPERUSER}' must keep the admin role"
            )));
        }
        if self.users.update_roles(username, new_roles) {
            self.tokens.revoke_user(username);
            Ok(())
        } else {
            Err(CorelamoError::NotFound(format!(
                "user '{username}'not found "
            )))
        }
    }

    /// `Ok(None)` means wrong credentials; `Err` means the token could not be issued.
    pub fn login(&self, username: &str, password: &str) -> Result<Option<Token>, CorelamoError> {
        if self.users.verify(username, password).is_none() {
            return Ok(None);
        }
        self.tokens.issue(username.to_owned()).map(Some)
    }
    pub fn logout(&self, token: &Token) -> bool {
        self.tokens.revoke(token)
    }
    pub fn authenticate(&self, token: &Token) -> Option<Principal> {
        let username = self.tokens.resolve_username(token)?;
        self.users.load_principal(&username)
    }

    pub fn check(
        &self,
        principal: &Principal,
        permission: &Permission,
    ) -> Result<(), CorelamoError> {
        let allowed = principal
            .roles
            .iter()
            .any(|role| self.policy.role_has_permission(role, permission));

        if allowed {
            Ok(())
        } else {
            Err(CorelamoError::PermissionDenied(format!(
                "user '{}' lacks permission '{:?}'",
                principal.id.0, permission
            )))
        }
    }
    pub fn list_users(&self) -> Result<Vec<ListUsers>, CorelamoError> {
        self.users
            .all_users_with_roles()
            .map_err(|e| CorelamoError::Internal(format!("reading the user store: {e}")))
    }
}
