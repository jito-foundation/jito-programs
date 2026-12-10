use anchor_lang::{AccountDeserialize, AccountSerialize, InstructionData, ToAccountMetas};
use jito_tip_distribution::state::{Config, TipDistributionAccount, ValidatorPayoutConfig};
use solana_program_test::{ProgramTest, ProgramTestContext};
use solana_sdk::{
    account::Account,
    clock::Clock,
    instruction::Instruction,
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

const EPOCH: u64 = 703;
const COMMISSION_BPS: u16 = 1000;

async fn send(
    ctx: &mut ProgramTestContext,
    ix: Instruction,
    signer: &Keypair,
) -> Result<(), TransactionError> {
    let blockhash = ctx.get_new_latest_blockhash().await.unwrap();
    let tx =
        Transaction::new_signed_with_payer(&[ix], Some(&signer.pubkey()), &[signer], blockhash);
    ctx.banks_client.process_transaction(tx).await.map_err(|e| {
        use solana_program_test::BanksClientError;
        match e {
            BanksClientError::TransactionError(e) => e,
            BanksClientError::SimulationError { err, .. } => err,
            other => panic!("unexpected banks error: {other:?}"),
        }
    })
}

fn tda_pda(vote: &Pubkey, epoch: u64) -> (Pubkey, u8) {
    Pubkey::find_program_address(
        &[
            TipDistributionAccount::SEED,
            vote.as_ref(),
            &epoch.to_le_bytes(),
        ],
        &PROGRAM_ID,
    )
}

fn payout_config_pda(vote: &Pubkey) -> (Pubkey, u8) {
    Pubkey::find_program_address(&[ValidatorPayoutConfig::SEED, vote.as_ref()], &PROGRAM_ID)
}

fn init_payout_config_ix(vote: &Pubkey, source_epoch: u64, payer: &Pubkey) -> Instruction {
    Instruction {
        program_id: PROGRAM_ID,
        accounts: jito_tip_distribution::accounts::InitializeValidatorPayoutConfig {
            config: Pubkey::find_program_address(&[Config::SEED], &PROGRAM_ID).0,
            validator_payout_config: payout_config_pda(vote).0,
            source_tip_distribution_account: tda_pda(vote, source_epoch).0,
            payer: *payer,
            system_program: system_program::id(),
        }
        .to_account_metas(None),
        data: jito_tip_distribution::instruction::InitializeValidatorPayoutConfig {}.data(),
    }
}

async fn set_epoch(ctx: &mut ProgramTestContext, epoch: u64) {
    let mut clock: Clock = ctx.banks_client.get_sysvar().await.unwrap();
    clock.epoch = epoch;
    ctx.set_sysvar(&clock);
}

/// Program state with a TDA already created by the node identity at [EPOCH].
async fn setup() -> (ProgramTestContext, Pubkey, Keypair, Pubkey) {
    let node = keypair_from_seed(&[2; 32]).unwrap();
    let vote = Pubkey::new_unique();
    let upload_authority = Pubkey::new_unique();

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
    test.add_account(
        node.pubkey(),
        Account::new(1_000_000_000, 0, &system_program::id()),
    );
    let mut ctx = test.start_with_context().await;

    set_epoch(&mut ctx, EPOCH).await;

    let payer = ctx.payer.insecure_clone();
    let (config, bump) = Pubkey::find_program_address(&[Config::SEED], &PROGRAM_ID);
    send(
        &mut ctx,
        Instruction {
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
                max_validator_commission_bps: 10_000,
                bump,
            }
            .data(),
        },
        &payer,
    )
    .await
    .unwrap();

    let (tda, tda_bump) = tda_pda(&vote, EPOCH);
    ctx.set_account(
        &tda,
        &legacy_tip_distribution_account(vote, upload_authority, EPOCH, tda_bump).into(),
    );

    (ctx, vote, node, upload_authority)
}

fn legacy_tip_distribution_account(
    vote: Pubkey,
    merkle_root_upload_authority: Pubkey,
    epoch: u64,
    bump: u8,
) -> Account {
    let mut data = Vec::with_capacity(TipDistributionAccount::SIZE);
    TipDistributionAccount {
        validator_vote_account: vote,
        merkle_root_upload_authority,
        merkle_root: None,
        epoch_created_at: epoch,
        validator_commission_bps: COMMISSION_BPS,
        expires_at: epoch.saturating_add(10),
        bump,
    }
    .try_serialize(&mut data)
    .unwrap();
    data.resize(TipDistributionAccount::SIZE, 0);
    Account {
        lamports: 1_000_000_000,
        data,
        owner: PROGRAM_ID,
        ..Account::default()
    }
}

/// Anyone may create the payout config, but every stored value is copied from the
/// validator's existing TDA, so the caller controls nothing.
#[tokio::test]
async fn test_initialize_validator_payout_config_copies_from_tda() {
    let (mut ctx, vote, _node, upload_authority) = setup().await;

    // A stranger pays the rent, not the validator.
    let stranger = ctx.payer.insecure_clone();
    send(
        &mut ctx,
        init_payout_config_ix(&vote, EPOCH, &stranger.pubkey()),
        &stranger,
    )
    .await
    .unwrap();

    let account = ctx
        .banks_client
        .get_account(payout_config_pda(&vote).0)
        .await
        .unwrap()
        .unwrap();
    let payout_config =
        ValidatorPayoutConfig::try_deserialize(&mut account.data.as_slice()).unwrap();

    assert_eq!(payout_config.validator_vote_account, vote);
    assert_eq!(payout_config.merkle_root_upload_authority, upload_authority);
    assert_eq!(payout_config.validator_commission_bps, COMMISSION_BPS);
}

/// The source TDA is seed-bound to the vote account it names, so a payout config for one
/// validator cannot be seeded from another validator's TDA.
#[tokio::test]
async fn test_payout_config_cannot_be_seeded_from_another_validators_tda() {
    let (mut ctx, vote, _node, _upload_authority) = setup().await;

    let attacker = ctx.payer.insecure_clone();
    let other_vote = Pubkey::new_unique();

    // Point the payout config PDA at `other_vote` while supplying the real validator's TDA.
    let mut ix = init_payout_config_ix(&vote, EPOCH, &attacker.pubkey());
    ix.accounts[1].pubkey = payout_config_pda(&other_vote).0;

    assert!(send(&mut ctx, ix, &attacker).await.is_err());
}

/// The payout config is a singleton per validator; it cannot be re-seeded from a
/// different TDA once created.
#[tokio::test]
async fn test_payout_config_cannot_be_initialized_twice() {
    let (mut ctx, vote, _node, _upload_authority) = setup().await;

    let payer = ctx.payer.insecure_clone();
    send(
        &mut ctx,
        init_payout_config_ix(&vote, EPOCH, &payer.pubkey()),
        &payer,
    )
    .await
    .unwrap();

    assert!(send(
        &mut ctx,
        init_payout_config_ix(&vote, EPOCH, &payer.pubkey()),
        &payer,
    )
    .await
    .is_err());
}

/// The previous epoch's TDA is accepted: the current epoch's may not exist yet, since a
/// validator only creates one on its first leader slot.
#[tokio::test]
async fn test_payout_config_accepts_previous_epoch_tda() {
    let (mut ctx, vote, _node, upload_authority) = setup().await;

    set_epoch(&mut ctx, EPOCH + 1).await;

    let payer = ctx.payer.insecure_clone();
    send(
        &mut ctx,
        init_payout_config_ix(&vote, EPOCH, &payer.pubkey()),
        &payer,
    )
    .await
    .unwrap();

    let account = ctx
        .banks_client
        .get_account(payout_config_pda(&vote).0)
        .await
        .unwrap()
        .unwrap();
    let payout_config =
        ValidatorPayoutConfig::try_deserialize(&mut account.data.as_slice()).unwrap();

    assert_eq!(payout_config.merkle_root_upload_authority, upload_authority);
    assert_eq!(payout_config.validator_commission_bps, COMMISSION_BPS);
}

/// An older TDA can hold payout terms the validator has since changed, so it cannot be used
/// to seed the config. Otherwise an arbitrary payer could latch in superseded terms.
#[tokio::test]
async fn test_payout_config_rejects_stale_tda() {
    let (mut ctx, vote, _node, _upload_authority) = setup().await;

    set_epoch(&mut ctx, EPOCH + 2).await;

    let attacker = ctx.payer.insecure_clone();
    assert!(send(
        &mut ctx,
        init_payout_config_ix(&vote, EPOCH, &attacker.pubkey()),
        &attacker,
    )
    .await
    .is_err());

    assert!(ctx
        .banks_client
        .get_account(payout_config_pda(&vote).0)
        .await
        .unwrap()
        .is_none());
}
