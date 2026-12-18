use anchor_lang::{AccountDeserialize, AccountSerialize, InstructionData, ToAccountMetas};
use jito_tip_distribution::{
    state::{Config, TipDistributionAccount, ValidatorPayoutConfig},
    ErrorCode,
};
use solana_program_test::{ProgramTest, ProgramTestContext};
use solana_sdk::{
    account::Account,
    clock::Clock,
    instruction::{Instruction, InstructionError},
    pubkey,
    pubkey::Pubkey,
    signature::{Keypair, Signer},
    signer::keypair::keypair_from_seed,
    transaction::{Transaction, TransactionError},
};
use solana_sdk_ids::{system_program, vote};

/// CI runs this against the `mainnet` build (`cargo build-sbf --features mainnet`).
const PROGRAM_ID: Pubkey = pubkey!("4R3gSG8BpU4t19KYj8CfnbtRpnT8gtk4dvTHxVRwc2r7");

/// node = new identity (seed 2), authorized voters {700: old (seed 1), 702: new}.
const VOTE_ACCOUNT: &[u8] =
    include_bytes!("../../vote-state/tests/fixtures/vote-account-rotation.bin");

async fn send(
    ctx: &mut ProgramTestContext,
    ix: Instruction,
    signer: &Keypair,
) -> Result<u64, TransactionError> {
    let blockhash = ctx.get_new_latest_blockhash().await.unwrap();
    let tx =
        Transaction::new_signed_with_payer(&[ix], Some(&signer.pubkey()), &[signer], blockhash);
    let result = ctx
        .banks_client
        .process_transaction_with_metadata(tx)
        .await
        .unwrap();
    result
        .result
        .map(|()| result.metadata.unwrap().compute_units_consumed)
}

fn payout_config_pda(vote: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[ValidatorPayoutConfig::SEED, vote.as_ref()], &PROGRAM_ID).0
}

/// How a caller supplies (or fails to supply) the required `validator_payout_config`.
#[derive(Clone, Copy, PartialEq)]
enum PayoutConfig {
    Supplied,
    /// A client that predates the account stops the list early.
    Truncated,
    /// A client that pads the slot with the program ID when it finds no config.
    ProgramIdPlaceholder,
}

fn anchor_error(code: anchor_lang::error::ErrorCode) -> Result<u64, TransactionError> {
    Err(TransactionError::InstructionError(
        0,
        InstructionError::Custom(code as u32),
    ))
}

fn program_error(code: ErrorCode) -> Result<u64, TransactionError> {
    Err(TransactionError::InstructionError(
        0,
        InstructionError::Custom(6000 + code as u32),
    ))
}

async fn init_tda(
    ctx: &mut ProgramTestContext,
    vote: &Pubkey,
    signer: &Keypair,
    epoch: u64,
) -> Result<u64, TransactionError> {
    init_tda_inner(ctx, vote, signer, epoch, PayoutConfig::Supplied, 1000).await
}

async fn init_tda_inner(
    ctx: &mut ProgramTestContext,
    vote: &Pubkey,
    signer: &Keypair,
    epoch: u64,
    payout_config: PayoutConfig,
    validator_commission_bps: u16,
) -> Result<u64, TransactionError> {
    let mut clock: Clock = ctx.banks_client.get_sysvar().await.unwrap();
    clock.epoch = epoch;
    ctx.set_sysvar(&clock);
    let (tda, bump) = Pubkey::find_program_address(
        &[
            TipDistributionAccount::SEED,
            vote.as_ref(),
            &epoch.to_le_bytes(),
        ],
        &PROGRAM_ID,
    );
    let mut accounts = jito_tip_distribution::accounts::InitializeTipDistributionAccount {
        config: Pubkey::find_program_address(&[Config::SEED], &PROGRAM_ID).0,
        tip_distribution_account: tda,
        validator_vote_account: *vote,
        validator_payout_config: payout_config_pda(vote),
        signer: signer.pubkey(),
        system_program: system_program::id(),
    }
    .to_account_metas(None);
    match payout_config {
        PayoutConfig::Supplied => {}
        PayoutConfig::Truncated => {
            accounts.pop();
        }
        PayoutConfig::ProgramIdPlaceholder => {
            accounts.last_mut().unwrap().pubkey = PROGRAM_ID;
        }
    }
    let ix = Instruction {
        program_id: PROGRAM_ID,
        accounts,
        data: jito_tip_distribution::instruction::InitializeTipDistributionAccount {
            merkle_root_upload_authority: Pubkey::new_unique(),
            validator_commission_bps,
            bump,
        }
        .data(),
    };
    send(ctx, ix, signer).await
}

struct Setup {
    ctx: ProgramTestContext,
    vote: Pubkey,
    /// Node identity before the rotation; the authorized voter through epoch 701.
    old: Keypair,
    /// Node identity after the rotation; the authorized voter from epoch 702 on.
    new: Keypair,
    /// Neither the node identity nor a recent authorized voter.
    other: Keypair,
    /// The upload authority stored in the payout config, when one was created.
    upload_authority: Option<Pubkey>,
}

/// Boots the program with an initialized [Config] and, if `with_payout_config`, a
/// [ValidatorPayoutConfig] for `vote` with a 1000 bps commission.
async fn setup(with_payout_config: bool) -> Setup {
    setup_with(with_payout_config.then_some(1000), 10_000).await
}

/// Like [setup], with an explicit payout config commission (`None` for no config) and
/// [Config::max_validator_commission_bps].
async fn setup_with(
    payout_commission_bps: Option<u16>,
    max_validator_commission_bps: u16,
) -> Setup {
    let old = keypair_from_seed(&[1; 32]).unwrap();
    let new = keypair_from_seed(&[2; 32]).unwrap();
    let (other, vote) = (Keypair::new(), Pubkey::new_unique());

    let mut test = ProgramTest::new("jito_tip_distribution", PROGRAM_ID, None);
    test.add_account(
        vote,
        Account {
            lamports: 1_000_000_000,
            data: VOTE_ACCOUNT.to_vec(),
            owner: vote::id(),
            ..Account::default()
        },
    );
    for key in [&old, &new, &other] {
        test.add_account(
            key.pubkey(),
            Account::new(1_000_000_000, 0, &system_program::id()),
        );
    }

    let upload_authority = payout_commission_bps.map(|validator_commission_bps| {
        let (payout_config, payout_config_bump) = Pubkey::find_program_address(
            &[ValidatorPayoutConfig::SEED, vote.as_ref()],
            &PROGRAM_ID,
        );
        let upload_authority = Pubkey::new_unique();
        let mut payout_config_data = Vec::with_capacity(ValidatorPayoutConfig::SIZE);
        ValidatorPayoutConfig {
            validator_vote_account: vote,
            merkle_root_upload_authority: upload_authority,
            validator_commission_bps,
            bump: payout_config_bump,
        }
        .try_serialize(&mut payout_config_data)
        .unwrap();
        payout_config_data.resize(ValidatorPayoutConfig::SIZE, 0);
        test.add_account(
            payout_config,
            Account {
                lamports: 1_000_000_000,
                data: payout_config_data,
                owner: PROGRAM_ID,
                ..Account::default()
            },
        );
        upload_authority
    });

    let mut ctx = test.start_with_context().await;

    let payer = ctx.payer.insecure_clone();
    let (config, bump) = Pubkey::find_program_address(&[Config::SEED], &PROGRAM_ID);
    let ix = Instruction {
        program_id: PROGRAM_ID,
        accounts: jito_tip_distribution::accounts::Initialize {
            config,
            system_program: system_program::id(),
            initializer: payer.pubkey(),
        }
        .to_account_metas(None),
        data: jito_tip_distribution::instruction::Initialize {
            authority: payer.pubkey(),
            expired_funds_account: payer.pubkey(),
            num_epochs_valid: 10,
            max_validator_commission_bps,
            bump,
        }
        .data(),
    };
    send(&mut ctx, ix, &payer).await.unwrap();

    Setup {
        ctx,
        vote,
        old,
        new,
        other,
        upload_authority,
    }
}

#[tokio::test]
async fn test_init_tip_distribution_account_during_identity_rotation() {
    let Setup {
        mut ctx,
        vote,
        old,
        new,
        other,
        ..
    } = setup(true).await;

    let unauthorized = program_error(ErrorCode::Unauthorized);
    // 701: node = new, voter = old. The old identity is still the scheduled leader.
    assert_eq!(init_tda(&mut ctx, &vote, &other, 701).await, unauthorized);
    let voter_cu = init_tda(&mut ctx, &vote, &old, 701).await.unwrap();
    // 702: voter = new, previous epoch's voter = old.
    init_tda(&mut ctx, &vote, &old, 702).await.unwrap();
    // 703: old is no longer a recent voter. The node identity always works.
    assert_eq!(init_tda(&mut ctx, &vote, &old, 703).await, unauthorized);
    let node_cu = init_tda(&mut ctx, &vote, &new, 703).await.unwrap();
    println!("compute units: node identity {node_cu}, authorized voter {voter_cu}");
}

/// Reads the payout terms off the TDA at `epoch`.
async fn tda_payout_terms(
    ctx: &mut ProgramTestContext,
    vote: &Pubkey,
    epoch: u64,
) -> (Pubkey, u16) {
    let tda = Pubkey::find_program_address(
        &[
            TipDistributionAccount::SEED,
            vote.as_ref(),
            &epoch.to_le_bytes(),
        ],
        &PROGRAM_ID,
    )
    .0;
    let account = ctx.banks_client.get_account(tda).await.unwrap().unwrap();
    let tda = TipDistributionAccount::try_deserialize(&mut account.data.as_slice()).unwrap();
    (
        tda.merkle_root_upload_authority,
        tda.validator_commission_bps,
    )
}

/// The payout config is mandatory: a TDA cannot be created without one, so the instruction
/// args can never supply the payout terms.
#[tokio::test]
async fn test_init_tip_distribution_account_requires_payout_config() {
    let Setup {
        mut ctx, vote, new, ..
    } = setup(false).await;

    use anchor_lang::error::ErrorCode as AnchorErrorCode;
    // A client that predates the account.
    assert_eq!(
        init_tda_inner(&mut ctx, &vote, &new, 703, PayoutConfig::Truncated, 1000).await,
        anchor_error(AnchorErrorCode::AccountNotEnoughKeys),
    );
    // A client that pads the slot when it finds no config.
    assert!(init_tda_inner(
        &mut ctx,
        &vote,
        &new,
        703,
        PayoutConfig::ProgramIdPlaceholder,
        1000
    )
    .await
    .is_err());
    // The correct PDA, but the validator never created its config.
    assert_eq!(
        init_tda_inner(&mut ctx, &vote, &new, 703, PayoutConfig::Supplied, 1000).await,
        anchor_error(AnchorErrorCode::AccountNotInitialized),
    );
}

/// The commission cap is checked against the payout config at TDA creation, so a config
/// created before [Config::max_validator_commission_bps] was lowered cannot exceed the cap.
#[tokio::test]
async fn test_commission_cap_enforced_on_payout_config() {
    let Setup {
        mut ctx, vote, new, ..
    } = setup_with(Some(5_000), 1_000).await;

    // The args are within the cap, but they are ignored.
    assert_eq!(
        init_tda_inner(&mut ctx, &vote, &new, 703, PayoutConfig::Supplied, 500).await,
        program_error(ErrorCode::MaxValidatorCommissionFeeBpsExceeded),
    );
}

/// The seed constraint still binds the account to the signing validator's vote account, so a
/// caller cannot substitute another validator's payout terms.
#[tokio::test]
async fn test_payout_config_must_match_vote_account() {
    let Setup {
        mut ctx, vote, new, ..
    } = setup(true).await;

    let mut clock: Clock = ctx.banks_client.get_sysvar().await.unwrap();
    clock.epoch = 703;
    ctx.set_sysvar(&clock);
    let (tda, bump) = Pubkey::find_program_address(
        &[
            TipDistributionAccount::SEED,
            vote.as_ref(),
            &703u64.to_le_bytes(),
        ],
        &PROGRAM_ID,
    );
    let ix = Instruction {
        program_id: PROGRAM_ID,
        accounts: jito_tip_distribution::accounts::InitializeTipDistributionAccount {
            config: Pubkey::find_program_address(&[Config::SEED], &PROGRAM_ID).0,
            tip_distribution_account: tda,
            validator_vote_account: vote,
            validator_payout_config: payout_config_pda(&Pubkey::new_unique()),
            signer: new.pubkey(),
            system_program: system_program::id(),
        }
        .to_account_metas(None),
        data: jito_tip_distribution::instruction::InitializeTipDistributionAccount {
            merkle_root_upload_authority: Pubkey::new_unique(),
            validator_commission_bps: 1000,
            bump,
        }
        .data(),
    };

    assert!(send(&mut ctx, ix, &new).await.is_err());
}

/// The payout config is authoritative: the instruction args are ignored in favor of the terms
/// the validator committed on-chain.
#[tokio::test]
async fn test_payout_config_overrides_instruction_args() {
    let Setup {
        mut ctx,
        vote,
        new,
        upload_authority,
        ..
    } = setup(true).await;

    // The args carry a fresh random upload authority and a different commission; the TDA must
    // carry the payout config's terms instead.
    init_tda_inner(&mut ctx, &vote, &new, 703, PayoutConfig::Supplied, 42)
        .await
        .unwrap();

    let (tda_upload_authority, tda_commission_bps) = tda_payout_terms(&mut ctx, &vote, 703).await;
    assert_eq!(Some(tda_upload_authority), upload_authority);
    assert_eq!(tda_commission_bps, 1000);
}
