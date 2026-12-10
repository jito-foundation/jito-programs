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

fn update_payout_config_ix(
    vote: &Pubkey,
    withdrawer: &Pubkey,
    merkle_root_upload_authority: Pubkey,
    validator_commission_bps: u16,
) -> Instruction {
    Instruction {
        program_id: PROGRAM_ID,
        accounts: jito_tip_distribution::accounts::UpdateValidatorPayoutConfig {
            config: Pubkey::find_program_address(&[Config::SEED], &PROGRAM_ID).0,
            validator_payout_config: payout_config_pda(vote).0,
            validator_vote_account: *vote,
            authorized_withdrawer: *withdrawer,
        }
        .to_account_metas(None),
        data: jito_tip_distribution::instruction::UpdateValidatorPayoutConfig {
            merkle_root_upload_authority,
            validator_commission_bps,
        }
        .data(),
    }
}

async fn read_payout_config(ctx: &mut ProgramTestContext, vote: &Pubkey) -> ValidatorPayoutConfig {
    let account = ctx
        .banks_client
        .get_account(payout_config_pda(vote).0)
        .await
        .unwrap()
        .unwrap();
    ValidatorPayoutConfig::try_deserialize(&mut account.data.as_slice()).unwrap()
}

/// Program state with a TDA and a [`ValidatorPayoutConfig`] already created at [EPOCH]
async fn setup() -> (ProgramTestContext, Pubkey, Keypair, Pubkey, Keypair) {
    let node = keypair_from_seed(&[2; 32]).unwrap();
    let withdrawer = keypair_from_seed(&[3; 32]).unwrap();
    let vote = Pubkey::new_unique();
    let upload_authority = Pubkey::new_unique();

    let mut vote_data = VOTE_ACCOUNT.to_vec();
    vote_data[36..68].copy_from_slice(&withdrawer.pubkey().to_bytes());

    let mut test = ProgramTest::new("jito_tip_distribution", PROGRAM_ID, None);
    test.add_account(
        vote,
        Account {
            lamports: 1_000_000_000,
            data: vote_data,
            owner: vote::id(),
            ..Account::default()
        },
    );
    for key in [&node, &withdrawer] {
        test.add_account(
            key.pubkey(),
            Account::new(1_000_000_000, 0, &system_program::id()),
        );
    }
    let mut ctx = test.start_with_context().await;

    let mut clock: Clock = ctx.banks_client.get_sysvar().await.unwrap();
    clock.epoch = EPOCH;
    ctx.set_sysvar(&clock);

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

    // A legacy TDA, created before payout configs existed. It is planted rather than created
    // through the program, which now requires the very config it is used to bootstrap.
    let (tda, tda_bump) = tda_pda(&vote, EPOCH);
    let mut tda_data = Vec::with_capacity(TipDistributionAccount::SIZE);
    TipDistributionAccount {
        validator_vote_account: vote,
        merkle_root_upload_authority: upload_authority,
        merkle_root: None,
        epoch_created_at: EPOCH,
        validator_commission_bps: COMMISSION_BPS,
        expires_at: EPOCH.saturating_add(10),
        bump: tda_bump,
    }
    .try_serialize(&mut tda_data)
    .unwrap();
    tda_data.resize(TipDistributionAccount::SIZE, 0);
    ctx.set_account(
        &tda,
        &Account {
            lamports: 1_000_000_000,
            data: tda_data,
            owner: PROGRAM_ID,
            ..Account::default()
        }
        .into(),
    );

    send(
        &mut ctx,
        Instruction {
            program_id: PROGRAM_ID,
            accounts: jito_tip_distribution::accounts::InitializeValidatorPayoutConfig {
                config,
                validator_payout_config: payout_config_pda(&vote).0,
                source_tip_distribution_account: tda,
                payer: payer.pubkey(),
                system_program: system_program::id(),
            }
            .to_account_metas(None),
            data: jito_tip_distribution::instruction::InitializeValidatorPayoutConfig {}.data(),
        },
        &payer,
    )
    .await
    .unwrap();

    (ctx, vote, node, upload_authority, withdrawer)
}

/// The authorized withdrawer can change the payout terms after creation.
#[tokio::test]
async fn test_withdrawer_can_update_payout_config() {
    let (mut ctx, vote, _node, _upload_authority, withdrawer) = setup().await;

    let new_authority = Pubkey::new_unique();
    send(
        &mut ctx,
        update_payout_config_ix(&vote, &withdrawer.pubkey(), new_authority, 250),
        &withdrawer,
    )
    .await
    .unwrap();

    let payout_config = read_payout_config(&mut ctx, &vote).await;
    assert_eq!(payout_config.merkle_root_upload_authority, new_authority);
    assert_eq!(payout_config.validator_commission_bps, 250);
    assert_eq!(payout_config.validator_vote_account, vote);
}

/// A hot key cannot change the payout terms: this is what keeps a compromised identity or
/// voter from redirecting tips.
#[tokio::test]
async fn test_non_withdrawer_cannot_update_payout_config() {
    let (mut ctx, vote, node, upload_authority, _withdrawer) = setup().await;

    // The node identity holds the vote account but not the withdrawer key.
    let attacker_authority = Pubkey::new_unique();
    assert!(send(
        &mut ctx,
        update_payout_config_ix(&vote, &node.pubkey(), attacker_authority, 10_000),
        &node,
    )
    .await
    .is_err());

    let payout_config = read_payout_config(&mut ctx, &vote).await;
    assert_eq!(payout_config.merkle_root_upload_authority, upload_authority);
    assert_eq!(payout_config.validator_commission_bps, COMMISSION_BPS);
}

/// Commission is capped by the [Config] account, same as at creation.
#[tokio::test]
async fn test_update_payout_config_rejects_commission_above_cap() {
    let (mut ctx, vote, _node, upload_authority, withdrawer) = setup().await;

    assert!(send(
        &mut ctx,
        update_payout_config_ix(&vote, &withdrawer.pubkey(), Pubkey::new_unique(), 10_001),
        &withdrawer,
    )
    .await
    .is_err());

    let payout_config = read_payout_config(&mut ctx, &vote).await;
    assert_eq!(payout_config.merkle_root_upload_authority, upload_authority);
    assert_eq!(payout_config.validator_commission_bps, COMMISSION_BPS);
}
