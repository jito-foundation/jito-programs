#![allow(deprecated)]

use anchor_lang::{prelude::*, solana_program::clock::Clock};
use solana_program::hash;
#[cfg(not(feature = "no-entrypoint"))]
use solana_security_txt::security_txt;

use crate::{
    state::{
        ClaimStatus, Config, MerkleRoot, MerkleRootUploadConfig, TipDistributionAccount,
        ValidatorPayoutConfig,
    },
    ErrorCode::Unauthorized,
};

#[cfg(not(feature = "no-entrypoint"))]
security_txt! {
    // Required fields
    name: "Jito Tip Distribution Program",
    project_url: "https://jito.network/",
    contacts: "email:support@jito.network",
    policy: "https://github.com/jito-foundation/jito-programs",
    // Optional Fields
    preferred_languages: "en",
    source_code: "https://github.com/jito-foundation/jito-programs",
    source_revision: std::env!("GIT_SHA"),
    source_release: std::env!("GIT_REF_NAME")
}

pub mod merkle_proof;
pub mod state;

#[cfg(feature = "mainnet")]
declare_id!("4R3gSG8BpU4t19KYj8CfnbtRpnT8gtk4dvTHxVRwc2r7");

#[cfg(not(feature = "mainnet"))]
declare_id!("DzvGET57TAgEDxvm3ERUM4GNcsAJdqjDLCne9sdfY4wf");

#[program(legacy_idl)]
pub mod jito_tip_distribution {
    use jito_programs_vote_state::VoteState;

    use super::*;
    use crate::ErrorCode::*;

    /// Initialize a singleton instance of the [Config] account.
    pub fn initialize(
        ctx: Context<Initialize>,
        authority: Pubkey,
        expired_funds_account: Pubkey,
        num_epochs_valid: u64,
        max_validator_commission_bps: u16,
        bump: u8,
    ) -> Result<()> {
        let cfg = &mut ctx.accounts.config;
        cfg.authority = authority;
        cfg.expired_funds_account = expired_funds_account;
        cfg.num_epochs_valid = num_epochs_valid;
        cfg.max_validator_commission_bps = max_validator_commission_bps;
        cfg.bump = bump;
        cfg.validate()?;

        Ok(())
    }

    /// Initialize a new [TipDistributionAccount] associated with the given validator vote key
    /// and current epoch. Payout terms are copied from the validator's [ValidatorPayoutConfig];
    /// the `merkle_root_upload_authority` and `validator_commission_bps` args are ignored and
    /// only kept so the instruction data layout stays compatible with existing clients.
    pub fn initialize_tip_distribution_account(
        ctx: Context<InitializeTipDistributionAccount>,
        merkle_root_upload_authority: Pubkey,
        validator_commission_bps: u16,
        bump: u8,
    ) -> Result<()> {
        let _ = (merkle_root_upload_authority, validator_commission_bps, bump);

        let payout_config = &ctx.accounts.validator_payout_config;
        let merkle_root_upload_authority = payout_config.merkle_root_upload_authority;
        let validator_commission_bps = payout_config.validator_commission_bps;

        if validator_commission_bps > ctx.accounts.config.max_validator_commission_bps {
            return Err(MaxValidatorCommissionFeeBpsExceeded.into());
        }

        let current_epoch = Clock::get()?.epoch;
        let vote_account = &ctx.accounts.validator_vote_account;
        let signer = ctx.accounts.signer.key;
        if VoteState::deserialize_node_pubkey(vote_account)? != *signer {
            let voters = VoteState::deserialize_authorized_voters(vote_account)?;
            let voter_for = |epoch| voters.range(..=epoch).next_back().map(|(_, voter)| voter);
            if voter_for(current_epoch) != Some(signer)
                && voter_for(current_epoch.saturating_sub(1)) != Some(signer)
            {
                return Err(Unauthorized.into());
            }
        }

        let distribution_acc = &mut ctx.accounts.tip_distribution_account;
        distribution_acc.validator_vote_account = ctx.accounts.validator_vote_account.key();
        distribution_acc.epoch_created_at = current_epoch;
        distribution_acc.validator_commission_bps = validator_commission_bps;
        distribution_acc.merkle_root_upload_authority = merkle_root_upload_authority;
        distribution_acc.merkle_root = None;
        distribution_acc.expires_at = current_epoch
            .checked_add(ctx.accounts.config.num_epochs_valid)
            .ok_or(ArithmeticError)?;
        distribution_acc.bump = ctx.bumps.tip_distribution_account;
        distribution_acc.validate()?;

        emit!(TipDistributionAccountInitializedEvent {
            tip_distribution_account: distribution_acc.key(),
        });

        Ok(())
    }

    /// Update config fields. Only the [Config] authority can invoke this.
    pub fn update_config(ctx: Context<UpdateConfig>, new_config: Config) -> Result<()> {
        UpdateConfig::auth(&ctx)?;

        let config = &mut ctx.accounts.config;
        config.authority = new_config.authority;
        config.expired_funds_account = new_config.expired_funds_account;
        config.num_epochs_valid = new_config.num_epochs_valid;
        config.max_validator_commission_bps = new_config.max_validator_commission_bps;
        config.validate()?;

        emit!(ConfigUpdatedEvent {
            authority: ctx.accounts.authority.key(),
        });

        Ok(())
    }

    /// Uploads a merkle root to the provided [TipDistributionAccount].
    ///
    /// This instruction may be invoked many times as long as the account is at least one epoch old and not expired; and
    /// no funds have already been claimed. Only the `merkle_root_upload_authority` has the
    /// authority to invoke.
    pub fn upload_merkle_root(
        ctx: Context<UploadMerkleRoot>,
        root: [u8; 32],
        max_total_claim: u64,
        max_num_nodes: u64,
    ) -> Result<()> {
        UploadMerkleRoot::auth(&ctx)?;

        let current_epoch = Clock::get()?.epoch;
        let distribution_acc = &mut ctx.accounts.tip_distribution_account;

        if let Some(merkle_root) = &distribution_acc.merkle_root {
            if merkle_root.num_nodes_claimed > 0 {
                return Err(Unauthorized.into());
            }
        }
        if current_epoch <= distribution_acc.epoch_created_at {
            return Err(PrematureMerkleRootUpload.into());
        }

        if current_epoch > distribution_acc.expires_at {
            return Err(ExpiredTipDistributionAccount.into());
        }

        distribution_acc.merkle_root = Some(MerkleRoot {
            root,
            max_total_claim,
            max_num_nodes,
            total_funds_claimed: 0,
            num_nodes_claimed: 0,
        });
        distribution_acc.validate()?;

        emit!(MerkleRootUploadedEvent {
            merkle_root_upload_authority: ctx.accounts.merkle_root_upload_authority.key(),
            tip_distribution_account: distribution_acc.key(),
        });

        Ok(())
    }

    /// Anyone can invoke this only after the [TipDistributionAccount] has expired.
    /// This instruction will return any rent back to `claimant` and close the account
    pub fn close_claim_status(ctx: Context<CloseClaimStatus>) -> Result<()> {
        let claim_status = &ctx.accounts.claim_status;

        // can only claim after claim_status has expired to prevent draining.
        if Clock::get()?.epoch <= claim_status.expires_at {
            return Err(PrematureCloseClaimStatus.into());
        }

        emit!(ClaimStatusClosedEvent {
            claim_status_payer: ctx.accounts.claim_status_payer.key(),
            claim_status_account: claim_status.key(),
        });

        Ok(())
    }

    /// Anyone can invoke this only after the [TipDistributionAccount] has expired.
    /// This instruction will send any unclaimed funds to the designated `expired_funds_account`
    /// before closing and returning the rent exempt funds to the validator.
    pub fn close_tip_distribution_account(
        ctx: Context<CloseTipDistributionAccount>,
        _epoch: u64,
    ) -> Result<()> {
        CloseTipDistributionAccount::auth(&ctx)?;

        let tip_distribution_account = &mut ctx.accounts.tip_distribution_account;

        if Clock::get()?.epoch <= tip_distribution_account.expires_at {
            return Err(PrematureCloseTipDistributionAccount.into());
        }

        let expired_amount = TipDistributionAccount::claim_expired(
            tip_distribution_account.to_account_info(),
            ctx.accounts.expired_funds_account.to_account_info(),
        )?;
        tip_distribution_account.validate()?;

        emit!(TipDistributionAccountClosedEvent {
            expired_funds_account: ctx.accounts.expired_funds_account.key(),
            tip_distribution_account: tip_distribution_account.key(),
            expired_amount,
        });

        Ok(())
    }

    /// Claims tokens from the [TipDistributionAccount].
    pub fn claim(ctx: Context<Claim>, bump: u8, amount: u64, proof: Vec<[u8; 32]>) -> Result<()> {
        Claim::auth(&ctx)?;

        let claim_status = &mut ctx.accounts.claim_status;
        claim_status.bump = bump;

        let claimant_account = &mut ctx.accounts.claimant;
        let tip_distribution_account = &mut ctx.accounts.tip_distribution_account;

        let clock = Clock::get()?;
        if clock.epoch > tip_distribution_account.expires_at {
            return Err(ExpiredTipDistributionAccount.into());
        }

        // Redundant check since we shouldn't be able to init a claim status account using the same seeds.
        if claim_status.is_claimed {
            return Err(FundsAlreadyClaimed.into());
        }

        let tip_distribution_info = tip_distribution_account.to_account_info();
        let tip_distribution_epoch_expires_at = tip_distribution_account.expires_at;
        let merkle_root = tip_distribution_account
            .merkle_root
            .as_mut()
            .ok_or(RootNotUploaded)?;

        // Verify the merkle proof.
        let node = &hash::hashv(&[
            &[0u8],
            &hash::hashv(&[&claimant_account.key().to_bytes(), &amount.to_le_bytes()]).to_bytes(),
        ]);

        if !merkle_proof::verify(proof, merkle_root.root, node.to_bytes()) {
            return Err(InvalidProof.into());
        }

        TipDistributionAccount::claim(
            tip_distribution_info,
            claimant_account.to_account_info(),
            amount,
        )?;

        // Mark it claimed.
        claim_status.amount = amount;
        claim_status.is_claimed = true;
        claim_status.slot_claimed_at = clock.slot;
        claim_status.claimant = claimant_account.key();
        claim_status.claim_status_payer = ctx.accounts.payer.key();
        claim_status.expires_at = tip_distribution_epoch_expires_at;

        merkle_root.total_funds_claimed = merkle_root
            .total_funds_claimed
            .checked_add(amount)
            .ok_or(ArithmeticError)?;
        if merkle_root.total_funds_claimed > merkle_root.max_total_claim {
            return Err(ExceedsMaxClaim.into());
        }

        merkle_root.num_nodes_claimed = merkle_root
            .num_nodes_claimed
            .checked_add(1)
            .ok_or(ArithmeticError)?;
        if merkle_root.num_nodes_claimed > merkle_root.max_num_nodes {
            return Err(ExceedsMaxNumNodes.into());
        }

        emit!(ClaimedEvent {
            tip_distribution_account: tip_distribution_account.key(),
            payer: ctx.accounts.payer.key(),
            claimant: claimant_account.key(),
            amount
        });

        tip_distribution_account.validate()?;

        Ok(())
    }

    /// Initialize a [ValidatorPayoutConfig] for the validator that owns `source_tip_distribution_account`.
    pub fn initialize_validator_payout_config(
        ctx: Context<InitializeValidatorPayoutConfig>,
    ) -> Result<()> {
        let source = &ctx.accounts.source_tip_distribution_account;

        let current_epoch = Clock::get()?.epoch;
        if source.epoch_created_at > current_epoch
            || current_epoch.saturating_sub(source.epoch_created_at) > 1
        {
            return Err(StaleTipDistributionAccountForPayoutConfig.into());
        }

        let payout_config = &mut ctx.accounts.validator_payout_config;
        payout_config.validator_vote_account = source.validator_vote_account;
        payout_config.merkle_root_upload_authority = source.merkle_root_upload_authority;
        payout_config.validator_commission_bps = source.validator_commission_bps;
        payout_config.bump = ctx.bumps.validator_payout_config;
        payout_config.validate()?;

        emit!(ValidatorPayoutConfigInitializedEvent {
            validator_payout_config: payout_config.key(),
            validator_vote_account: payout_config.validator_vote_account,
        });

        Ok(())
    }

    /// Initialize a [`ValidatorPayoutConfig`] with caller-supplied values. Only the vote
    /// account's authorized withdrawer may invoke this
    pub fn initialize_validator_payout_config_with_withdrawer(
        ctx: Context<InitializeValidatorPayoutConfigWithWithdrawer>,
        merkle_root_upload_authority: Pubkey,
        validator_commission_bps: u16,
    ) -> Result<()> {
        if validator_commission_bps > ctx.accounts.config.max_validator_commission_bps {
            return Err(MaxValidatorCommissionFeeBpsExceeded.into());
        }

        let vote_account = &ctx.accounts.validator_vote_account;
        let authorized_withdrawer = VoteState::deserialize_authorized_withdrawer(vote_account)?;
        if authorized_withdrawer.ne(ctx.accounts.authorized_withdrawer.key) {
            return Err(Unauthorized.into());
        }

        let payout_config = &mut ctx.accounts.validator_payout_config;
        payout_config.validator_vote_account = vote_account.key();
        payout_config.merkle_root_upload_authority = merkle_root_upload_authority;
        payout_config.validator_commission_bps = validator_commission_bps;
        payout_config.bump = ctx.bumps.validator_payout_config;
        payout_config.validate()?;

        emit!(ValidatorPayoutConfigInitializedEvent {
            validator_payout_config: payout_config.key(),
            validator_vote_account: payout_config.validator_vote_account,
        });

        Ok(())
    }

    /// Update an existing [`ValidatorPayoutConfig`]. Only the vote account's authorized
    /// withdrawer may invoke this
    pub fn update_validator_payout_config(
        ctx: Context<UpdateValidatorPayoutConfig>,
        merkle_root_upload_authority: Pubkey,
        validator_commission_bps: u16,
    ) -> Result<()> {
        if validator_commission_bps > ctx.accounts.config.max_validator_commission_bps {
            return Err(MaxValidatorCommissionFeeBpsExceeded.into());
        }

        let vote_account = &ctx.accounts.validator_vote_account;
        let authorized_withdrawer = VoteState::deserialize_authorized_withdrawer(vote_account)?;
        if authorized_withdrawer.ne(ctx.accounts.authorized_withdrawer.key) {
            return Err(Unauthorized.into());
        }

        let payout_config = &mut ctx.accounts.validator_payout_config;
        payout_config.merkle_root_upload_authority = merkle_root_upload_authority;
        payout_config.validator_commission_bps = validator_commission_bps;
        payout_config.validate()?;

        emit!(ValidatorPayoutConfigUpdatedEvent {
            validator_payout_config: payout_config.key(),
            validator_vote_account: payout_config.validator_vote_account,
            merkle_root_upload_authority,
            validator_commission_bps,
        });

        Ok(())
    }

    pub fn initialize_merkle_root_upload_config(
        ctx: Context<InitializeMerkleRootUploadConfig>,
        authority: Pubkey,
        original_authority: Pubkey,
    ) -> Result<()> {
        // Call the authorize function
        InitializeMerkleRootUploadConfig::auth(&ctx)?;

        // Set the bump and override authority
        let merkle_root_upload_config = &mut ctx.accounts.merkle_root_upload_config;
        merkle_root_upload_config.override_authority = authority;
        merkle_root_upload_config.original_upload_authority = original_authority;
        merkle_root_upload_config.bump = ctx.bumps.merkle_root_upload_config;
        Ok(())
    }

    pub fn update_merkle_root_upload_config(
        ctx: Context<UpdateMerkleRootUploadConfig>,
        authority: Pubkey,
        original_authority: Pubkey,
    ) -> Result<()> {
        // Call the authorize function
        UpdateMerkleRootUploadConfig::auth(&ctx)?;

        // Update override authority
        let merkle_root_upload_config = &mut ctx.accounts.merkle_root_upload_config;
        merkle_root_upload_config.override_authority = authority;
        merkle_root_upload_config.original_upload_authority = original_authority;

        Ok(())
    }

    pub fn migrate_tda_merkle_root_upload_authority(
        ctx: Context<MigrateTdaMerkleRootUploadAuthority>,
    ) -> Result<()> {
        let distribution_account = &mut ctx.accounts.tip_distribution_account;
        // Validate TDA has no MerkleRoot uploaded to it
        if distribution_account.merkle_root.is_some() {
            return Err(InvalidTdaForMigration.into());
        }
        // Validate the TDA key is the acceptable original authority (i.e. the original Jito Lab's authority)
        if distribution_account.merkle_root_upload_authority
            != ctx
                .accounts
                .merkle_root_upload_config
                .original_upload_authority
        {
            return Err(InvalidTdaForMigration.into());
        }

        // Change the TDA's root upload authority
        distribution_account.merkle_root_upload_authority =
            ctx.accounts.merkle_root_upload_config.override_authority;

        Ok(())
    }
}

#[error_code]
pub enum ErrorCode {
    #[msg("Account failed validation.")]
    AccountValidationFailure,

    #[msg("Encountered an arithmetic under/overflow error.")]
    ArithmeticError,

    #[msg("The maximum number of funds to be claimed has been exceeded.")]
    ExceedsMaxClaim,

    #[msg("The maximum number of claims has been exceeded.")]
    ExceedsMaxNumNodes,

    #[msg("The given TipDistributionAccount has expired.")]
    ExpiredTipDistributionAccount,

    #[msg("The funds for the given index and TipDistributionAccount have already been claimed.")]
    FundsAlreadyClaimed,

    #[msg("Supplied invalid parameters.")]
    InvalidParameters,

    #[msg("The given proof is invalid.")]
    InvalidProof,

    #[msg("Failed to deserialize the supplied vote account data.")]
    InvalidVoteAccountData,

    #[msg("Validator's commission basis points must be less than or equal to the Config account's max_validator_commission_bps.")]
    MaxValidatorCommissionFeeBpsExceeded,

    #[msg("The given TipDistributionAccount is not ready to be closed.")]
    PrematureCloseTipDistributionAccount,

    #[msg("The given ClaimStatus account is not ready to be closed.")]
    PrematureCloseClaimStatus,

    #[msg("Must wait till at least one epoch after the tip distribution account was created to upload the merkle root.")]
    PrematureMerkleRootUpload,

    #[msg("No merkle root has been uploaded to the given TipDistributionAccount.")]
    RootNotUploaded,

    #[msg("Unauthorized signer.")]
    Unauthorized,

    #[msg("TDA not valid for migration.")]
    InvalidTdaForMigration,

    #[msg("The given TipDistributionAccount is too old to seed a ValidatorPayoutConfig; it must be from the current or previous epoch.")]
    StaleTipDistributionAccountForPayoutConfig,
}

#[derive(Accounts)]
pub struct CloseClaimStatus<'info> {
    #[account(seeds = [Config::SEED], bump)]
    pub config: Account<'info, Config>,

    // bypass seed check since owner check prevents attacker from passing in invalid data
    // account can only be transferred to us if it is zeroed, failing the deserialization check
    #[account(
        mut,
        close = claim_status_payer,
        constraint = claim_status_payer.key() == claim_status.claim_status_payer
    )]
    pub claim_status: Account<'info, ClaimStatus>,

    /// CHECK: This is checked against claim_status in the constraint
    /// Receiver of the funds.
    #[account(mut)]
    pub claim_status_payer: UncheckedAccount<'info>,
}

#[derive(Accounts)]
pub struct Initialize<'info> {
    #[account(
        init,
        seeds = [Config::SEED],
        bump,
        payer = initializer,
        space = Config::SIZE,
        rent_exempt = enforce
    )]
    pub config: Account<'info, Config>,

    pub system_program: Program<'info, System>,

    #[account(mut)]
    pub initializer: Signer<'info>,
}

#[derive(Accounts)]
#[instruction(
    _merkle_root_upload_authority: Pubkey,
    _validator_commission_bps: u16,
    _bump: u8
)]
pub struct InitializeTipDistributionAccount<'info> {
    pub config: Account<'info, Config>,

    #[account(
        init,
        seeds = [
            TipDistributionAccount::SEED,
            validator_vote_account.key().as_ref(),
            Clock::get().unwrap().epoch.to_le_bytes().as_ref(),
        ],
        bump,
        payer = signer,
        space = TipDistributionAccount::SIZE,
        rent_exempt = enforce
    )]
    pub tip_distribution_account: Account<'info, TipDistributionAccount>,

    /// CHECK: Safe because we check the vote program is the owner before deserialization.
    /// The validator's vote account is used to check this transaction's signer.
    pub validator_vote_account: UncheckedAccount<'info>,

    /// The vote account's node identity, or its authorized voter for this or the previous epoch.
    #[account(mut)]
    pub signer: Signer<'info>,

    pub system_program: Program<'info, System>,

    /// Supplies this account's payout terms. Seeded by the vote account, so another
    /// validator's config cannot be substituted.
    #[account(
        seeds = [
            ValidatorPayoutConfig::SEED,
            validator_vote_account.key().as_ref(),
        ],
        bump = validator_payout_config.bump,
    )]
    pub validator_payout_config: Account<'info, ValidatorPayoutConfig>,
}

#[derive(Accounts)]
pub struct UpdateConfig<'info> {
    #[account(mut, rent_exempt = enforce)]
    pub config: Account<'info, Config>,

    #[account(mut)]
    pub authority: Signer<'info>,
}

impl UpdateConfig<'_> {
    fn auth(ctx: &Context<UpdateConfig>) -> Result<()> {
        if ctx.accounts.config.authority != ctx.accounts.authority.key() {
            Err(Unauthorized.into())
        } else {
            Ok(())
        }
    }
}

#[derive(Accounts)]
#[instruction(epoch: u64)]
pub struct CloseTipDistributionAccount<'info> {
    pub config: Account<'info, Config>,

    /// CHECK: safe see auth fn
    #[account(mut)]
    pub expired_funds_account: UncheckedAccount<'info>,

    #[account(
        mut,
        close = validator_vote_account,
        seeds = [
            TipDistributionAccount::SEED,
            validator_vote_account.key().as_ref(),
            epoch.to_le_bytes().as_ref(),
        ],
        bump,
    )]
    pub tip_distribution_account: Account<'info, TipDistributionAccount>,

    /// CHECK: safe see auth fn
    #[account(mut)]
    pub validator_vote_account: UncheckedAccount<'info>,

    /// Anyone can crank this instruction.
    #[account(mut)]
    pub signer: Signer<'info>,
}

impl CloseTipDistributionAccount<'_> {
    fn auth(ctx: &Context<CloseTipDistributionAccount>) -> Result<()> {
        if ctx.accounts.config.expired_funds_account != ctx.accounts.expired_funds_account.key() {
            Err(Unauthorized.into())
        } else {
            Ok(())
        }
    }
}

#[derive(Accounts)]
#[instruction(_bump: u8, _amount: u64, _proof: Vec<[u8; 32]>)]
pub struct Claim<'info> {
    pub config: Account<'info, Config>,

    #[account(mut, rent_exempt = enforce)]
    pub tip_distribution_account: Account<'info, TipDistributionAccount>,

    pub merkle_root_upload_authority: Signer<'info>,

    /// Status of the claim. Used to prevent the same party from claiming multiple times.
    #[account(
        init,
        rent_exempt = enforce,
        seeds = [
            ClaimStatus::SEED,
            claimant.key().as_ref(),
            tip_distribution_account.key().as_ref()
        ],
        bump,
        space = ClaimStatus::SIZE,
        payer = payer
    )]
    pub claim_status: Account<'info, ClaimStatus>,

    /// CHECK: This is safe.
    /// Receiver of the funds.
    #[account(mut)]
    pub claimant: UncheckedAccount<'info>,

    /// Who is paying for the claim.
    #[account(mut)]
    pub payer: Signer<'info>,

    pub system_program: Program<'info, System>,
}
impl Claim<'_> {
    fn auth(ctx: &Context<Claim>) -> Result<()> {
        if ctx.accounts.merkle_root_upload_authority.key()
            != ctx
                .accounts
                .tip_distribution_account
                .merkle_root_upload_authority
        {
            Err(Unauthorized.into())
        } else {
            Ok(())
        }
    }
}

#[derive(Accounts)]
pub struct UploadMerkleRoot<'info> {
    pub config: Account<'info, Config>,

    #[account(mut, rent_exempt = enforce)]
    pub tip_distribution_account: Account<'info, TipDistributionAccount>,

    #[account(mut)]
    pub merkle_root_upload_authority: Signer<'info>,
}

impl UploadMerkleRoot<'_> {
    fn auth(ctx: &Context<UploadMerkleRoot>) -> Result<()> {
        if ctx.accounts.merkle_root_upload_authority.key()
            != ctx
                .accounts
                .tip_distribution_account
                .merkle_root_upload_authority
        {
            Err(Unauthorized.into())
        } else {
            Ok(())
        }
    }
}

#[derive(Accounts)]
pub struct InitializeValidatorPayoutConfig<'info> {
    #[account(seeds = [Config::SEED], bump)]
    pub config: Account<'info, Config>,

    #[account(
        init,
        seeds = [
            ValidatorPayoutConfig::SEED,
            source_tip_distribution_account.validator_vote_account.as_ref(),
        ],
        bump,
        payer = payer,
        space = ValidatorPayoutConfig::SIZE,
        rent_exempt = enforce
    )]
    pub validator_payout_config: Account<'info, ValidatorPayoutConfig>,

    #[account(
        seeds = [
            TipDistributionAccount::SEED,
            source_tip_distribution_account.validator_vote_account.as_ref(),
            source_tip_distribution_account.epoch_created_at.to_le_bytes().as_ref(),
        ],
        bump = source_tip_distribution_account.bump,
    )]
    pub source_tip_distribution_account: Account<'info, TipDistributionAccount>,

    #[account(mut)]
    pub payer: Signer<'info>,

    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct InitializeValidatorPayoutConfigWithWithdrawer<'info> {
    #[account(seeds = [Config::SEED], bump)]
    pub config: Account<'info, Config>,

    #[account(
        init,
        seeds = [
            ValidatorPayoutConfig::SEED,
            validator_vote_account.key().as_ref(),
        ],
        bump,
        payer = authorized_withdrawer,
        space = ValidatorPayoutConfig::SIZE,
        rent_exempt = enforce
    )]
    pub validator_payout_config: Account<'info, ValidatorPayoutConfig>,

    /// CHECK: Safe because we check the vote program is the owner before deserialization.
    pub validator_vote_account: AccountInfo<'info>,

    /// Must be the vote account's authorized withdrawer.
    #[account(mut)]
    pub authorized_withdrawer: Signer<'info>,

    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct UpdateValidatorPayoutConfig<'info> {
    #[account(seeds = [Config::SEED], bump)]
    pub config: Account<'info, Config>,

    #[account(
        mut,
        seeds = [
            ValidatorPayoutConfig::SEED,
            validator_vote_account.key().as_ref(),
        ],
        bump = validator_payout_config.bump,
        rent_exempt = enforce,
    )]
    pub validator_payout_config: Account<'info, ValidatorPayoutConfig>,

    /// CHECK: Safe because we check the vote program is the owner before deserialization.
    pub validator_vote_account: AccountInfo<'info>,

    /// Must be the vote account's authorized withdrawer.
    pub authorized_withdrawer: Signer<'info>,
}

#[derive(Accounts)]
pub struct InitializeMerkleRootUploadConfig<'info> {
    #[account(mut, rent_exempt = enforce)]
    pub config: Account<'info, Config>,

    #[account(
        init,
        rent_exempt = enforce,
        seeds = [
            MerkleRootUploadConfig::SEED,
        ],
        bump,
        space = MerkleRootUploadConfig::SIZE,
        payer = payer
    )]
    pub merkle_root_upload_config: Account<'info, MerkleRootUploadConfig>,

    pub authority: Signer<'info>,

    #[account(mut)]
    pub payer: Signer<'info>,

    pub system_program: Program<'info, System>,
}

impl InitializeMerkleRootUploadConfig<'_> {
    fn auth(ctx: &Context<InitializeMerkleRootUploadConfig>) -> Result<()> {
        if ctx.accounts.config.authority != ctx.accounts.authority.key() {
            Err(Unauthorized.into())
        } else {
            Ok(())
        }
    }
}

#[derive(Accounts)]
pub struct UpdateMerkleRootUploadConfig<'info> {
    #[account(rent_exempt = enforce)]
    pub config: Account<'info, Config>,

    #[account(
        mut,
        seeds = [MerkleRootUploadConfig::SEED],
        bump,
        rent_exempt = enforce,
    )]
    pub merkle_root_upload_config: Account<'info, MerkleRootUploadConfig>,

    pub authority: Signer<'info>,

    pub system_program: Program<'info, System>,
}

impl UpdateMerkleRootUploadConfig<'_> {
    fn auth(ctx: &Context<UpdateMerkleRootUploadConfig>) -> Result<()> {
        if ctx.accounts.config.authority != ctx.accounts.authority.key() {
            Err(Unauthorized.into())
        } else {
            Ok(())
        }
    }
}

#[derive(Accounts)]
pub struct MigrateTdaMerkleRootUploadAuthority<'info> {
    #[account(mut, rent_exempt = enforce)]
    pub tip_distribution_account: Account<'info, TipDistributionAccount>,

    #[account(
        seeds = [MerkleRootUploadConfig::SEED],
        bump,
        rent_exempt = enforce,
    )]
    pub merkle_root_upload_config: Account<'info, MerkleRootUploadConfig>,
}

// Events

#[event]
pub struct TipDistributionAccountInitializedEvent {
    pub tip_distribution_account: Pubkey,
}

#[event]
pub struct ValidatorPayoutConfigInitializedEvent {
    pub validator_payout_config: Pubkey,
    pub validator_vote_account: Pubkey,
}

#[event]
pub struct ValidatorPayoutConfigUpdatedEvent {
    pub validator_payout_config: Pubkey,
    pub validator_vote_account: Pubkey,
    pub merkle_root_upload_authority: Pubkey,
    pub validator_commission_bps: u16,
}

#[event]
pub struct ValidatorCommissionBpsUpdatedEvent {
    pub tip_distribution_account: Pubkey,
    pub old_commission_bps: u16,
    pub new_commission_bps: u16,
}

#[event]
pub struct MerkleRootUploadAuthorityUpdatedEvent {
    pub old_authority: Pubkey,
    pub new_authority: Pubkey,
}

#[event]
pub struct ConfigUpdatedEvent {
    /// Who updated it.
    authority: Pubkey,
}

#[event]
pub struct ClaimedEvent {
    /// [TipDistributionAccount] claimed from.
    pub tip_distribution_account: Pubkey,

    /// User that paid for the claim, may or may not be the same as claimant.
    pub payer: Pubkey,

    /// Account that received the funds.
    pub claimant: Pubkey,

    /// Amount of funds to distribute.
    pub amount: u64,
}

#[event]
pub struct MerkleRootUploadedEvent {
    /// Who uploaded the root.
    pub merkle_root_upload_authority: Pubkey,

    /// Where the root was uploaded to.
    pub tip_distribution_account: Pubkey,
}

#[event]
pub struct TipDistributionAccountClosedEvent {
    /// Account where unclaimed funds were transferred to.
    pub expired_funds_account: Pubkey,

    /// [TipDistributionAccount] closed.
    pub tip_distribution_account: Pubkey,

    /// Unclaimed amount transferred.
    pub expired_amount: u64,
}

#[event]
pub struct ClaimStatusClosedEvent {
    /// Account where funds were transferred to.
    pub claim_status_payer: Pubkey,

    /// [ClaimStatus] account that was closed.
    pub claim_status_account: Pubkey,
}
