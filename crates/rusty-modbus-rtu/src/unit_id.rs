//! Physical RTU Unit Identifier address classes.

use std::fmt;

/// Direction in which a physical RTU Unit Identifier is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtuUnitIdRole {
    /// Destination of a client request; zero is the broadcast address.
    ClientDestination,
}

impl fmt::Display for RtuUnitIdRole {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ClientDestination => formatter.write_str("client destination (0..=247)"),
        }
    }
}

impl RtuUnitIdRole {
    /// Validate a Unit Identifier for this address role.
    ///
    /// Client destinations accept 0 through 247. This does not restrict which
    /// operations broadcast.
    ///
    /// # Errors
    ///
    /// Returns [`RtuUnitIdError`] when `unit_id` is outside the role's range.
    pub const fn validate(self, unit_id: u8) -> Result<(), RtuUnitIdError> {
        let highest = match self {
            Self::ClientDestination => 247,
        };
        if unit_id > highest {
            return Err(RtuUnitIdError {
                unit_id,
                role: self,
            });
        }
        Ok(())
    }
}

/// A Unit Identifier outside the allowed physical RTU address class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("RTU unit ID {unit_id} is invalid for {role}")]
pub struct RtuUnitIdError {
    unit_id: u8,
    role: RtuUnitIdRole,
}

impl RtuUnitIdError {
    /// Return the rejected Unit Identifier.
    #[must_use]
    pub const fn unit_id(&self) -> u8 {
        self.unit_id
    }

    /// Return the address role used for validation.
    #[must_use]
    pub const fn role(&self) -> RtuUnitIdRole {
        self.role
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_destination_boundaries() {
        for unit_id in [0, 1, 247] {
            assert_eq!(RtuUnitIdRole::ClientDestination.validate(unit_id), Ok(()));
        }
        for unit_id in [248, 255] {
            let error = RtuUnitIdRole::ClientDestination
                .validate(unit_id)
                .unwrap_err();
            assert_eq!(error.unit_id(), unit_id);
            assert_eq!(error.role(), RtuUnitIdRole::ClientDestination);
        }
    }
}
