use std::{
    path::{Path, PathBuf},
    str::FromStr,
};

use anchor_lang::{prelude::Pubkey, system_program, AccountDeserialize};
use anyhow::anyhow;
use clap::{Args, Parser, Subcommand};
use jito_tip_distribution::state::{
    ClaimStatus, Config, TipDistributionAccount, ValidatorPayoutConfig,
};
use jito_tip_distribution_sdk::{
    derive_config_account_address, derive_tip_distribution_account_address,
    derive_validator_payout_config_address,
    instruction::{
        initialize_validator_payout_config_ix,
        initialize_validator_payout_config_with_withdrawer_ix, update_config_ix,
        update_validator_payout_config_ix, InitializeValidatorPayoutConfigAccounts,
        InitializeValidatorPayoutConfigArgs, InitializeValidatorPayoutConfigWithWithdrawerAccounts,
        InitializeValidatorPayoutConfigWithWithdrawerArgs, UpdateConfigAccounts, UpdateConfigArgs,
        UpdateValidatorPayoutConfigAccounts, UpdateValidatorPayoutConfigArgs,
    },
};
use solana_client::{rpc_client::RpcClient, rpc_config::CommitmentConfig};
use solana_sdk::{
    instruction::Instruction,
    signer::{
        keypair::{read_keypair_file, Keypair},
        Signer,
    },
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
        vote_account: Pubkey,
    },

    /// Initialize a validator payout config, copying the settings from the validator's most
    /// recent tip distribution account (current epoch, falling back to the previous one).
    /// Permissionless: anyone may pay for and submit this.
    InitializeValidatorPayoutConfig {
        /// Path to the keypair paying for the new account's rent
        #[arg(long)]
        payer_keypair_path: PathBuf,

        /// Validator vote account pubkey
        #[arg(long)]
        vote_account: Pubkey,
    },

    /// Initialize a validator payout config with caller-supplied settings, signed by the vote
    /// account's authorized withdrawer. Use this to bootstrap a validator that has no tip
    /// distribution account to copy from. Both settings are required here, since there is no
    /// existing account to inherit them from.
    InitializeValidatorPayoutConfigWithWithdrawer(WithdrawerPayoutConfigArgs),

    /// Update an existing validator payout config. Only the vote account's authorized
    /// withdrawer may do this. Any setting left unspecified keeps its current on-chain value.
    UpdateValidatorPayoutConfig(WithdrawerPayoutConfigArgs),
}

/// Arguments shared by the withdrawer-signed payout config instructions.
#[derive(Args)]
struct WithdrawerPayoutConfigArgs {
    /// Path to the vote account's authorized withdrawer keypair. Also funds the new account's
    /// rent when initializing.
    #[arg(long)]
    withdrawer_keypair_path: PathBuf,

    /// Path to a keypair that pays the transaction fee
    #[arg(long)]
    fee_payer_keypair_path: Option<PathBuf>,

    /// Validator vote account pubkey
    #[arg(long)]
    vote_account: Pubkey,

    /// Merkle root upload authority pubkey. Required when initializing; when updating, defaults
    /// to the current on-chain value.
    #[arg(long)]
    merkle_root_upload_authority: Option<Pubkey>,

    /// Validator commission BPS. Must be <= the Config's max_validator_commission_bps. Required
    /// when initializing; when updating, defaults to the current on-chain value.
    #[arg(long)]
    validator_commission_bps: Option<u16>,
}

/// Reads a keypair from disk, reporting the offending path as an error rather than panicking.
fn read_keypair(path: &Path) -> anyhow::Result<Keypair> {
    read_keypair_file(path)
        .map_err(|e| anyhow!("Failed to read keypair file {}: {e}", path.display()))
}

/// Signs `instruction` with `fee_payer` plus any `additional_signers`, then sends and confirms.
///
/// A signer that is also the fee payer is dropped from `additional_signers`, since the message
/// has a single slot for it and signing the same slot twice is redundant.
fn send_instruction(
    client: &RpcClient,
    instruction: Instruction,
    fee_payer: &Keypair,
    additional_signers: &[&Keypair],
) -> anyhow::Result<()> {
    let mut signers = vec![fee_payer];
    signers.extend(
        additional_signers
            .iter()
            .filter(|signer| signer.pubkey() != fee_payer.pubkey()),
    );

    let transaction = Transaction::new_signed_with_payer(
        &[instruction],
        Some(&fee_payer.pubkey()),
        &signers,
        client.get_latest_blockhash()?,
    );

    let signature = client.send_and_confirm_transaction_with_spinner(&transaction)?;
    println!("Transaction Signature: {}", signature);

    Ok(())
}

/// Finds the [TipDistributionAccount] the permissionless initialize path can copy from.
///
/// The program only accepts a TDA from the current or previous epoch, so try both.
fn resolve_source_tip_distribution_account(
    client: &RpcClient,
    program_id: &Pubkey,
    vote_pubkey: &Pubkey,
) -> anyhow::Result<(Pubkey, u64)> {
    let current_epoch = client.get_epoch_info()?.epoch;

    for epoch in (current_epoch.saturating_sub(1)..=current_epoch).rev() {
        let (tip_dist_pda, _) =
            derive_tip_distribution_account_address(program_id, vote_pubkey, epoch);

        if client
            .get_account_with_commitment(&tip_dist_pda, client.commitment())?
            .value
            .is_some_and(|account| account.owner == *program_id)
        {
            return Ok((tip_dist_pda, epoch));
        }
    }

    Err(anyhow!(
        "No tip distribution account found for vote account {vote_pubkey} in epoch {current_epoch} or the one before. \
         Use initialize-validator-payout-config-with-withdrawer instead."
    ))
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    let program_id = Pubkey::from_str(&cli.program_id)?;

    let client = RpcClient::new_with_commitment(cli.rpc_url, CommitmentConfig::confirmed());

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
            let (payout_config_pda, _) =
                derive_validator_payout_config_address(&program_id, &vote_account);
            println!("Validator Payout Config Address: {}", payout_config_pda);

            let account_data = client.get_account(&payout_config_pda)?.data;
            let payout_config =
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
            let payer_keypair = read_keypair(&payer_keypair_path)?;

            let (config_pda, _) = derive_config_account_address(&program_id);
            let (payout_config_pda, _) =
                derive_validator_payout_config_address(&program_id, &vote_account);
            let (source_tip_dist_pda, source_epoch) =
                resolve_source_tip_distribution_account(&client, &program_id, &vote_account)?;

            println!("Validator Payout Config Address: {}", payout_config_pda);
            println!(
                "Source Tip Distribution Account: {} (epoch {})",
                source_tip_dist_pda, source_epoch
            );

            let instruction = initialize_validator_payout_config_ix(
                program_id,
                InitializeValidatorPayoutConfigArgs,
                InitializeValidatorPayoutConfigAccounts {
                    config: config_pda,
                    validator_payout_config: payout_config_pda,
                    source_tip_distribution_account: source_tip_dist_pda,
                    payer: payer_keypair.pubkey(),
                    system_program: system_program::ID,
                },
            );

            send_instruction(&client, instruction, &payer_keypair, &[])?;
        }

        Commands::InitializeValidatorPayoutConfigWithWithdrawer(WithdrawerPayoutConfigArgs {
            withdrawer_keypair_path,
            fee_payer_keypair_path,
            vote_account,
            merkle_root_upload_authority,
            validator_commission_bps,
        }) => {
            let merkle_root_upload_authority = merkle_root_upload_authority.ok_or_else(|| {
                anyhow!("--merkle-root-upload-authority is required when initializing")
            })?;
            let validator_commission_bps = validator_commission_bps.ok_or_else(|| {
                anyhow!("--validator-commission-bps is required when initializing")
            })?;

            let withdrawer_keypair = read_keypair(&withdrawer_keypair_path)?;
            let fee_payer_keypair = match &fee_payer_keypair_path {
                Some(path) => Some(read_keypair(path)?),
                None => None,
            };

            let (config_pda, _) = derive_config_account_address(&program_id);
            let (payout_config_pda, _) =
                derive_validator_payout_config_address(&program_id, &vote_account);
            println!("Validator Payout Config Address: {}", payout_config_pda);

            let instruction = initialize_validator_payout_config_with_withdrawer_ix(
                program_id,
                InitializeValidatorPayoutConfigWithWithdrawerArgs {
                    merkle_root_upload_authority,
                    validator_commission_bps,
                },
                InitializeValidatorPayoutConfigWithWithdrawerAccounts {
                    config: config_pda,
                    validator_payout_config: payout_config_pda,
                    validator_vote_account: vote_account,
                    authorized_withdrawer: withdrawer_keypair.pubkey(),
                    system_program: system_program::ID,
                },
            );

            send_instruction(
                &client,
                instruction,
                fee_payer_keypair.as_ref().unwrap_or(&withdrawer_keypair),
                &[&withdrawer_keypair],
            )?;
        }

        Commands::UpdateValidatorPayoutConfig(WithdrawerPayoutConfigArgs {
            withdrawer_keypair_path,
            fee_payer_keypair_path,
            vote_account,
            merkle_root_upload_authority,
            validator_commission_bps,
        }) => {
            let withdrawer_keypair = read_keypair(&withdrawer_keypair_path)?;
            let fee_payer_keypair = match &fee_payer_keypair_path {
                Some(path) => Some(read_keypair(path)?),
                None => None,
            };

            let (config_pda, _) = derive_config_account_address(&program_id);
            let (payout_config_pda, _) =
                derive_validator_payout_config_address(&program_id, &vote_account);
            println!("Validator Payout Config Address: {}", payout_config_pda);

            // The instruction overwrites both fields, so fill in whatever the caller omitted
            // with the current on-chain value instead of forcing them to re-type it.
            let (merkle_root_upload_authority, validator_commission_bps) =
                match (merkle_root_upload_authority, validator_commission_bps) {
                    (Some(authority), Some(commission_bps)) => (authority, commission_bps),
                    (authority, commission_bps) => {
                        let account_data = client.get_account(&payout_config_pda)?.data;
                        let current =
                            ValidatorPayoutConfig::try_deserialize(&mut account_data.as_slice())?;

                        (
                            authority.unwrap_or(current.merkle_root_upload_authority),
                            commission_bps.unwrap_or(current.validator_commission_bps),
                        )
                    }
                };

            println!(
                "  Merkle Root Upload Authority: {}",
                merkle_root_upload_authority
            );
            println!("  Validator Commission BPS: {}", validator_commission_bps);

            let instruction = update_validator_payout_config_ix(
                program_id,
                UpdateValidatorPayoutConfigArgs {
                    merkle_root_upload_authority,
                    validator_commission_bps,
                },
                UpdateValidatorPayoutConfigAccounts {
                    config: config_pda,
                    validator_payout_config: payout_config_pda,
                    validator_vote_account: vote_account,
                    authorized_withdrawer: withdrawer_keypair.pubkey(),
                },
            );

            send_instruction(
                &client,
                instruction,
                fee_payer_keypair.as_ref().unwrap_or(&withdrawer_keypair),
                &[&withdrawer_keypair],
            )?;
        }
    }

    Ok(())
}
