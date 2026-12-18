// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Desktop application entry point. The window arrives with spike S1.

use domain::product;

fn main() {
    println!("{} {}", product::NAME, env!("CARGO_PKG_VERSION"));
}

#[cfg(test)]
mod tests {
    #[test]
    fn binary_name_matches_the_product() {
        assert_eq!(env!("CARGO_BIN_NAME"), domain::product::BINARY);
    }
}
