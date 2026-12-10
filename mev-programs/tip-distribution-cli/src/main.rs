use std::{path::PathBuf, str::FromStr};

use anchor_lang::{prelude::Pubkey, system_program, AccountDeserialize, Discriminator};
use anyhow::anyhow;
use clap::{Parser, Subcommand};
use jito_tip_distribution::state::{
    ClaimStatus, Config, TipDistributionAccount, ValidatorPayoutConfig,
};
use jito_tip_distribution_sdk::{
    derive_config_account_address, derive_tip_distribution_account_address,
    derive_validator_payout_config_address,
    instruction::{
        initialize_validator_payout_config_ix, update_config_ix,
        InitializeValidatorPayoutConfigAccounts, InitializeValidatorPayoutConfigArgs,
        UpdateConfigAccounts, UpdateConfigArgs,
    },
};
use solana_account_decoder::UiAccountEncoding;
use solana_client::{
    rpc_client::RpcClient,
    rpc_config::{RpcAccountInfoConfig, RpcProgramAccountsConfig},
    rpc_filter::{Memcmp, RpcFilterType},
};
use solana_sdk::{
    signer::{keypair::read_keypair_file, Signer},
    transaction::Transaction,
};

#[derive(Parser)]
#[command(author, version, about, long_about = None)]
struct Cli {
    /// RPC URL for the Solana cluster
    #[arg(short, long, default_value = "http://localhost:8899")]
    rpc_url: String,

    /// Tip Distribution program ID
    #[arg(
        short,
        long,
        default_value = "4R3gSG8BpU4t19KYj8CfnbtRpnT8gtk4dvTHxVRwc2r7"
    )]
    program_id: String,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Get the config account information
    GetConfig,

    /// Get tip distribution account information for a specific validator and epoch
    GetTipDistributionAccount {
        /// Validator vote account pubkey
        #[arg(long)]
        vote_account: String,

        /// Epoch for the tip distribution account
        #[arg(long)]
        epoch: u64,
    },

    /// Get claim status for a specific validator, epoch and claimant
    GetClaimStatus {
        /// Validator vote account pubkey
        #[arg(long)]
        vote_account: String,

        /// Epoch for the tip distribution account
        #[arg(long)]
        epoch: u64,

        /// Claimant pubkey
        #[arg(long)]
        claimant: String,
    },

    /// Update the config account information
    UpdateConfig {
        /// Authority pubkey
        #[arg(long)]
        authority: String,

        /// Expired funds account pubkey
        #[arg(long)]
        expired_funds_account: String,

        /// Number of epochs valid
        #[arg(long)]
        num_epochs_valid: u64,

        /// Max validator commission BPS
        #[arg(long)]
        max_validator_commission_bps: u16,

        /// Bump
        #[arg(long)]
        bump: u8,
    },

    /// Get the validator payout config account information for a specific validator
    GetValidatorPayoutConfig {
        /// Validator vote account pubkey
        #[arg(long)]
        vote_account: String,
    },

    /// Initialize a validator payout config, copying the settings from the validator's most
    /// recent tip distribution account (current epoch, falling back to the previous one)
    InitializeValidatorPayoutConfig {
        /// Path to the keypair paying for the new account's rent
        #[arg(long)]
        payer_keypair_path: PathBuf,

        /// Validator vote account pubkey
        #[arg(long)]
        vote_account: String,
    },

    /// Initialize validator payout configs in bulk for every validator that has a tip
    /// distribution account for the given epoch but no payout config yet
    InitializeValidatorPayoutConfigs {
        /// Path to the keypair paying for the new accounts' rent
        #[arg(long)]
        payer_keypair_path: PathBuf,

        /// Epoch whose tip distribution accounts are used as the source.
        /// Defaults to the previous epoch. Must be the current epoch or the one before it.
        #[arg(long)]
        epoch: Option<u64>,

        /// Number of payout configs to initialize per transaction
        #[arg(long, default_value_t = 5)]
        batch_size: usize,

        /// Print what would be done without sending any transactions
        #[arg(long)]
        dry_run: bool,
    },
}

/// Fetches every [TipDistributionAccount] owned by the program that was created at `epoch`.
///
/// The accounts are filtered server-side by discriminator and data size. The epoch itself is
/// matched client-side because the `Option<MerkleRoot>` field before `epoch_created_at` makes
/// its byte offset depend on whether a merkle root has been uploaded, so a memcmp filter on
/// the epoch would silently miss accounts.
fn fetch_tip_distribution_accounts_for_epoch(
    client: &RpcClient,
    program_id: &Pubkey,
    epoch: u64,
) -> anyhow::Result<Vec<(Pubkey, TipDistributionAccount)>> {
    let config = RpcProgramAccountsConfig {
        filters: Some(vec![
            RpcFilterType::DataSize(TipDistributionAccount::SIZE as u64),
            RpcFilterType::Memcmp(Memcmp::new_raw_bytes(
                0,
                TipDistributionAccount::DISCRIMINATOR.to_vec(),
            )),
        ]),
        account_config: RpcAccountInfoConfig {
            encoding: Some(UiAccountEncoding::Base64),
            commitment: Some(client.commitment()),
            ..Default::default()
        },
        ..Default::default()
    };

    let mut accounts = Vec::new();
    for (pubkey, ui_account) in client.get_program_ui_accounts_with_config(program_id, config)? {
        let data = ui_account
            .data
            .decode()
            .ok_or_else(|| anyhow!("Failed to decode account data for {}", pubkey))?;
        let tda = TipDistributionAccount::try_deserialize(&mut data.as_slice())?;
        if tda.epoch_created_at == epoch {
            accounts.push((pubkey, tda));
        }
    }

    // Keep output stable across runs.
    accounts.sort_by_key(|(pubkey, _)| *pubkey);

    Ok(accounts)
}

/// Finds a tip distribution account usable as the source for a [ValidatorPayoutConfig].
///
/// The program only accepts an account created in the current epoch or the one immediately
/// before it, so prefer the current epoch and fall back to the previous one.
fn resolve_source_tip_distribution_account(
    client: &RpcClient,
    program_id: &Pubkey,
    vote_pubkey: &Pubkey,
) -> anyhow::Result<(Pubkey, u64)> {
    let current_epoch = client.get_epoch_info()?.epoch;

    let candidates = match current_epoch.checked_sub(1) {
        Some(previous_epoch) => vec![current_epoch, previous_epoch],
        None => vec![current_epoch],
    };

    for epoch in &candidates {
        let (tip_dist_pda, _) =
            derive_tip_distribution_account_address(program_id, vote_pubkey, *epoch);

        // `get_account` errors when the account does not exist, so check existence first.
        if client
            .get_account_with_commitment(&tip_dist_pda, client.commitment())?
            .value
            .is_some()
        {
            return Ok((tip_dist_pda, *epoch));
        }
    }

    Err(anyhow!(
        "No tip distribution account found for vote account {} in epochs {:?}. \
         Initialize one for the current epoch, or use the authorized withdrawer instruction instead.",
        vote_pubkey,
        candidates
    ))
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    let program_id = Pubkey::from_str(&cli.program_id)?;

    let client = RpcClient::new(cli.rpc_url);

    match cli.command {
        Commands::GetConfig => {
            let (config_pda, _) = derive_config_account_address(&program_id);
            println!("Config Account Address: {}", config_pda);

            let config_data = client.get_account(&config_pda)?.data;
            let config: Config = Config::try_deserialize(&mut config_data.as_slice())?;

            println!("Config Account Data:");
            println!("  Authority: {}", config.authority);
            println!("  Expired Funds Account: {}", config.expired_funds_account);
            println!("  Num Epochs Valid: {}", config.num_epochs_valid);
            println!(
                "  Max Validator Commission BPS: {}",
                config.max_validator_commission_bps
            );
            println!("  Bump: {}", config.bump);
        }

        Commands::GetTipDistributionAccount {
            vote_account,
            epoch,
        } => {
            let vote_pubkey = Pubkey::from_str(&vote_account)?;
            let (tip_dist_pda, _) =
                derive_tip_distribution_account_address(&program_id, &vote_pubkey, epoch);
            println!("Tip Distribution Account Address: {}", tip_dist_pda);

            let account_data = client.get_account(&tip_dist_pda)?.data;
            let tip_dist: TipDistributionAccount =
                TipDistributionAccount::try_deserialize(&mut account_data.as_slice())?;

            println!("Tip Distribution Account Data:");
            println!("  Vote Account: {}", tip_dist.validator_vote_account);
            println!(
                "  Merkle Root Upload Authority: {}",
                tip_dist.merkle_root_upload_authority
            );
            println!("  Epoch Created At: {}", tip_dist.epoch_created_at);
            println!(
                "  Validator Commission BPS: {}",
                tip_dist.validator_commission_bps
            );
            println!("  Expires At: {}", tip_dist.expires_at);
            println!("  Bump: {}", tip_dist.bump);

            if let Some(merkle_root) = tip_dist.merkle_root {
                println!("  Merkle Root:");
                println!("    Root: {:?}", merkle_root.root);
                println!("    Max Total Claim: {}", merkle_root.max_total_claim);
                println!("    Max Num Nodes: {}", merkle_root.max_num_nodes);
                println!(
                    "    Total Funds Claimed: {}",
                    merkle_root.total_funds_claimed
                );
                println!("    Num Nodes Claimed: {}", merkle_root.num_nodes_claimed);
            } else {
                println!("  Merkle Root: None");
            }
        }

        Commands::GetClaimStatus {
            vote_account,
            epoch,
            claimant,
        } => {
            let vote_pubkey = Pubkey::from_str(&vote_account)?;
            let claimant_pubkey = Pubkey::from_str(&claimant)?;

            // First get the tip distribution account address
            let (tip_dist_pda, _) =
                derive_tip_distribution_account_address(&program_id, &vote_pubkey, epoch);

            // Then derive claim status PDA using same seeds as in the program
            let (claim_status_pda, _) = Pubkey::find_program_address(
                &[
                    ClaimStatus::SEED,
                    claimant_pubkey.as_ref(),
                    tip_dist_pda.as_ref(),
                ],
                &program_id,
            );
            println!("Claim Status Account Address: {}", claim_status_pda);

            let account_data = client.get_account(&claim_status_pda)?.data;
            let claim_status: ClaimStatus =
                ClaimStatus::try_deserialize(&mut account_data.as_slice())?;

            println!("Claim Status Data:");
            println!("  Is Claimed: {}", claim_status.is_claimed);
            println!("  Claimant: {}", claim_status.claimant);
            println!("  Claim Status Payer: {}", claim_status.claim_status_payer);
            println!("  Slot Claimed At: {}", claim_status.slot_claimed_at);
            println!("  Amount: {}", claim_status.amount);
            println!("  Expires At: {}", claim_status.expires_at);
            println!("  Bump: {}", claim_status.bump);
        }

        Commands::UpdateConfig {
            authority,
            expired_funds_account,
            num_epochs_valid,
            max_validator_commission_bps,
            bump,
        } => {
            let authority_pubkey = Pubkey::from_str(&authority)?;
            let expired_funds_account_pubkey = Pubkey::from_str(&expired_funds_account)?;

            let config = Config {
                authority: authority_pubkey,
                expired_funds_account: expired_funds_account_pubkey,
                num_epochs_valid,
                max_validator_commission_bps,
                bump,
            };

            let accounts = UpdateConfigAccounts {
                config: Pubkey::default(),
                authority: authority_pubkey,
            };

            let instruction = update_config_ix(
                program_id,
                UpdateConfigArgs { new_config: config },
                accounts,
            );

            let serialized_data = instruction.data;
            let base58_data = bs58::encode(serialized_data).into_string();
            println!("Base58 Serialized Data: {}", base58_data);
        }

        Commands::GetValidatorPayoutConfig { vote_account } => {
            let vote_pubkey = Pubkey::from_str(&vote_account)?;
            let (payout_config_pda, _) =
                derive_validator_payout_config_address(&program_id, &vote_pubkey);
            println!("Validator Payout Config Address: {}", payout_config_pda);

            let account_data = client.get_account(&payout_config_pda)?.data;
            let payout_config: ValidatorPayoutConfig =
                ValidatorPayoutConfig::try_deserialize(&mut account_data.as_slice())?;

            println!("Validator Payout Config Data:");
            println!("  Vote Account: {}", payout_config.validator_vote_account);
            println!(
                "  Merkle Root Upload Authority: {}",
                payout_config.merkle_root_upload_authority
            );
            println!(
                "  Validator Commission BPS: {}",
                payout_config.validator_commission_bps
            );
            println!("  Bump: {}", payout_config.bump);
        }

        Commands::InitializeValidatorPayoutConfig {
            payer_keypair_path,
            vote_account,
        } => {
            let payer_keypair =
                read_keypair_file(&payer_keypair_path).expect("Failed to read payer keypair file");

            let vote_pubkey = Pubkey::from_str(&vote_account)?;
            let (config_pda, _) = derive_config_account_address(&program_id);
            let (payout_config_pda, _) =
                derive_validator_payout_config_address(&program_id, &vote_pubkey);
            let (tip_dist_pda, source_epoch) =
                resolve_source_tip_distribution_account(&client, &program_id, &vote_pubkey)?;

            println!("Validator Payout Config Address: {}", payout_config_pda);
            println!(
                "Source Tip Distribution Account: {} (epoch {})",
                tip_dist_pda, source_epoch
            );

            let instruction = initialize_validator_payout_config_ix(
                program_id,
                InitializeValidatorPayoutConfigArgs,
                InitializeValidatorPayoutConfigAccounts {
                    config: config_pda,
                    validator_payout_config: payout_config_pda,
                    source_tip_distribution_account: tip_dist_pda,
                    payer: payer_keypair.pubkey(),
                    system_program: system_program::ID,
                },
            );

            let blockhash = client.get_latest_blockhash()?;
            let transaction = Transaction::new_signed_with_payer(
                &[instruction],
                Some(&payer_keypair.pubkey()),
                &[&payer_keypair],
                blockhash,
            );
            let signature = client.send_and_confirm_transaction_with_spinner(&transaction)?;
            println!("Transaction Signature: {}", signature);
        }

        Commands::InitializeValidatorPayoutConfigs {
            payer_keypair_path,
            epoch,
            batch_size,
            dry_run,
        } => {
            if batch_size == 0 {
                return Err(anyhow!("--batch-size must be greater than zero"));
            }

            let payer_keypair =
                read_keypair_file(&payer_keypair_path).expect("Failed to read payer keypair file");

            let current_epoch = client.get_epoch_info()?.epoch;
            let source_epoch = match epoch {
                Some(epoch) => epoch,
                None => current_epoch.saturating_sub(1),
            };

            // The program rejects anything older than the previous epoch, so fail before
            // building transactions that are guaranteed to be rejected on-chain.
            if source_epoch > current_epoch || current_epoch.saturating_sub(source_epoch) > 1 {
                return Err(anyhow!(
                    "Epoch {} is not usable as a payout config source at current epoch {}. \
                     Only the current epoch or the one immediately before it are accepted.",
                    source_epoch,
                    current_epoch
                ));
            }

            println!(
                "Fetching tip distribution accounts for epoch {}...",
                source_epoch
            );
            let tip_distribution_accounts =
                fetch_tip_distribution_accounts_for_epoch(&client, &program_id, source_epoch)?;
            println!(
                "Found {} tip distribution account(s) for epoch {}",
                tip_distribution_accounts.len(),
                source_epoch
            );

            // Skip validators that already have a payout config, so the command is re-runnable.
            let payout_config_pdas: Vec<Pubkey> = tip_distribution_accounts
                .iter()
                .map(|(_, tda)| {
                    derive_validator_payout_config_address(&program_id, &tda.validator_vote_account)
                        .0
                })
                .collect();

            let mut existing = vec![];
            for chunk in payout_config_pdas.chunks(100) {
                existing.extend(client.get_multiple_accounts(chunk)?);
            }

            let pending: Vec<(Pubkey, Pubkey, Pubkey)> = tip_distribution_accounts
                .iter()
                .zip(payout_config_pdas.iter())
                .zip(existing.iter())
                .filter(|(_, account)| account.is_none())
                .map(|(((tda_pubkey, tda), payout_config_pda), _)| {
                    (tda.validator_vote_account, *payout_config_pda, *tda_pubkey)
                })
                .collect();

            println!(
                "{} already initialized, {} to create",
                tip_distribution_accounts
                    .len()
                    .saturating_sub(pending.len()),
                pending.len()
            );

            if pending.is_empty() {
                return Ok(());
            }

            let (config_pda, _) = derive_config_account_address(&program_id);

            if dry_run {
                for (vote_account, payout_config_pda, tda_pubkey) in &pending {
                    println!(
                        "  would create {} for vote account {} (source {})",
                        payout_config_pda, vote_account, tda_pubkey
                    );
                }
                println!(
                    "Dry run: {} transaction(s) would be sent",
                    pending.len().div_ceil(batch_size)
                );
                return Ok(());
            }

            let mut succeeded = 0usize;
            let mut failed = 0usize;

            for (batch_index, batch) in pending.chunks(batch_size).enumerate() {
                let instructions: Vec<_> = batch
                    .iter()
                    .map(|(_, payout_config_pda, tda_pubkey)| {
                        initialize_validator_payout_config_ix(
                            program_id,
                            InitializeValidatorPayoutConfigArgs,
                            InitializeValidatorPayoutConfigAccounts {
                                config: config_pda,
                                validator_payout_config: *payout_config_pda,
                                source_tip_distribution_account: *tda_pubkey,
                                payer: payer_keypair.pubkey(),
                                system_program: system_program::ID,
                            },
                        )
                    })
                    .collect();

                // Fetch a fresh blockhash per batch; a bulk run can outlive one blockhash.
                let blockhash = client.get_latest_blockhash()?;
                let transaction = Transaction::new_signed_with_payer(
                    &instructions,
                    Some(&payer_keypair.pubkey()),
                    &[&payer_keypair],
                    blockhash,
                );

                // Keep going on failure so one bad batch doesn't abort the whole run.
                match client.send_and_confirm_transaction_with_spinner(&transaction) {
                    Ok(signature) => {
                        succeeded = succeeded.saturating_add(batch.len());
                        println!(
                            "Batch {} ({} config(s)) confirmed: {}",
                            batch_index.saturating_add(1),
                            batch.len(),
                            signature
                        );
                    }
                    Err(err) => {
                        failed = failed.saturating_add(batch.len());
                        eprintln!(
                            "Batch {} ({} config(s)) failed: {}",
                            batch_index.saturating_add(1),
                            batch.len(),
                            err
                        );
                        for (vote_account, _, _) in batch {
                            eprintln!("  vote account: {}", vote_account);
                        }
                    }
                }
            }

            println!("Done. {} created, {} failed.", succeeded, failed);

            if failed > 0 {
                return Err(anyhow!(
                    "{} payout config(s) failed to initialize; re-run to retry just those",
                    failed
                ));
            }
        }
    }

    Ok(())
}
