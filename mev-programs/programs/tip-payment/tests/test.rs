#[cfg(test)]
mod tests {
    use agave_reserved_account_keys::ReservedAccountKeys;
    use anchor_lang::{
        error::{ErrorCode, ERROR_CODE_OFFSET},
        prelude::borsh,
        AccountDeserialize, AccountSerialize, Discriminator, InstructionData, ToAccountMetas,
    };
    use jito_tip_distribution::state::{MerkleRoot, TipDistributionAccount};
    use jito_tip_payment::{
        Config, InitBumps, TipPaymentAccount, TipPaymentError, ALLOWED_BLOCK_BUILDERS,
        CONFIG_ACCOUNT_SEED, TIP_ACCOUNT_SEED_0, TIP_ACCOUNT_SEED_1, TIP_ACCOUNT_SEED_2,
        TIP_ACCOUNT_SEED_3, TIP_ACCOUNT_SEED_4, TIP_ACCOUNT_SEED_5, TIP_ACCOUNT_SEED_6,
        TIP_ACCOUNT_SEED_7, TIP_DISTRIBUTION_ACCOUNT_DISCRIMINATOR, TIP_DISTRIBUTION_PROGRAM_ID,
    };
    use solana_commitment_config::CommitmentLevel;
    use solana_program_test::{BanksClient, ProgramTest, ProgramTestContext};
    use solana_sdk::{
        account::{Account, ReadableAccount},
        clock::Clock,
        hash::Hash,
        instruction::{AccountMeta, Instruction, InstructionError},
        pubkey::Pubkey,
        rent::Rent,
        signature::{Keypair, Signer},
        transaction::{Transaction, TransactionError},
    };
    use solana_sdk_ids::{bpf_loader_upgradeable, system_program};
    use solana_system_interface::instruction::transfer;

    async fn get_test(initial_accounts: &[(Pubkey, Account)]) -> ProgramTestContext {
        let mut test = ProgramTest::default();
        test.deactivate_feature(agave_feature_set::remove_accounts_executable_flag_checks::id());
        test.add_upgradeable_program_to_genesis("jito_tip_payment", &jito_tip_payment::id());
        test.add_upgradeable_program_to_genesis(
            "jito_tip_distribution",
            &jito_tip_distribution::id(),
        );

        for (pubkey, account) in initial_accounts {
            test.add_account(*pubkey, account.clone());
        }

        test.start_with_context().await
    }

    /// Like [get_test], but also stores a valid tip distribution account for the current epoch
    /// and returns its address.
    async fn get_test_with_tda(
        initial_accounts: &[(Pubkey, Account)],
    ) -> (ProgramTestContext, Pubkey) {
        get_test_with_tda_lamports(initial_accounts, None).await
    }

    /// Like [get_test_with_tda], with the tip distribution account holding `lamports` instead of
    /// the rent-exempt minimum.
    async fn get_test_with_tda_lamports(
        initial_accounts: &[(Pubkey, Account)],
        lamports: Option<u64>,
    ) -> (ProgramTestContext, Pubkey) {
        let mut context = get_test(initial_accounts).await;
        let epoch = current_epoch(&mut context.banks_client).await;
        let (tda, mut account) = tip_distribution_account(epoch, false);
        if let Some(lamports) = lamports {
            account.lamports = lamports;
        }
        context.set_account(&tda, &account.into());
        (context, tda)
    }

    async fn current_epoch(banks_client: &mut BanksClient) -> u64 {
        banks_client.get_sysvar::<Clock>().await.unwrap().epoch
    }

    fn get_tip_pdas() -> Vec<(Pubkey, u8)> {
        let tip_pda_0 =
            Pubkey::find_program_address(&[TIP_ACCOUNT_SEED_0], &jito_tip_payment::id());
        let tip_pda_1 =
            Pubkey::find_program_address(&[TIP_ACCOUNT_SEED_1], &jito_tip_payment::id());
        let tip_pda_2 =
            Pubkey::find_program_address(&[TIP_ACCOUNT_SEED_2], &jito_tip_payment::id());
        let tip_pda_3 =
            Pubkey::find_program_address(&[TIP_ACCOUNT_SEED_3], &jito_tip_payment::id());
        let tip_pda_4 =
            Pubkey::find_program_address(&[TIP_ACCOUNT_SEED_4], &jito_tip_payment::id());
        let tip_pda_5 =
            Pubkey::find_program_address(&[TIP_ACCOUNT_SEED_5], &jito_tip_payment::id());
        let tip_pda_6 =
            Pubkey::find_program_address(&[TIP_ACCOUNT_SEED_6], &jito_tip_payment::id());
        let tip_pda_7 =
            Pubkey::find_program_address(&[TIP_ACCOUNT_SEED_7], &jito_tip_payment::id());
        vec![
            tip_pda_0, tip_pda_1, tip_pda_2, tip_pda_3, tip_pda_4, tip_pda_5, tip_pda_6, tip_pda_7,
        ]
    }

    /// A `TipDistributionAccount` owned by the tip distribution program, as the validator crank
    /// creates it.
    fn tip_distribution_account(epoch_created_at: u64, merkle_root: bool) -> (Pubkey, Account) {
        let tda = TipDistributionAccount {
            validator_vote_account: Pubkey::new_unique(),
            merkle_root_upload_authority: Pubkey::new_unique(),
            merkle_root: merkle_root.then(|| MerkleRoot {
                root: [7; 32],
                max_total_claim: 1,
                max_num_nodes: 2,
                total_funds_claimed: 3,
                num_nodes_claimed: 4,
            }),
            epoch_created_at,
            validator_commission_bps: 800,
            expires_at: epoch_created_at + 10,
            bump: 255,
        };
        let mut data = Vec::with_capacity(TipDistributionAccount::SIZE);
        tda.try_serialize(&mut data).unwrap();
        data.resize(TipDistributionAccount::SIZE, 0);
        (
            Pubkey::new_unique(),
            Account {
                lamports: Rent::default().minimum_balance(data.len()),
                data,
                owner: TIP_DISTRIBUTION_PROGRAM_ID,
                executable: false,
                rent_epoch: u64::MAX,
            },
        )
    }

    fn change_tip_receiver_ix(
        old_tip_receiver: Pubkey,
        new_tip_receiver: Pubkey,
        block_builder: Pubkey,
        signer: Pubkey,
    ) -> Instruction {
        let tip_pdas = get_tip_pdas();
        Instruction {
            program_id: jito_tip_payment::id(),
            data: jito_tip_payment::instruction::ChangeTipReceiver {}.data(),
            accounts: jito_tip_payment::accounts::ChangeTipReceiver {
                config: get_config_pda().0,
                old_tip_receiver,
                new_tip_receiver,
                block_builder,
                tip_payment_account_0: tip_pdas[0].0,
                tip_payment_account_1: tip_pdas[1].0,
                tip_payment_account_2: tip_pdas[2].0,
                tip_payment_account_3: tip_pdas[3].0,
                tip_payment_account_4: tip_pdas[4].0,
                tip_payment_account_5: tip_pdas[5].0,
                tip_payment_account_6: tip_pdas[6].0,
                tip_payment_account_7: tip_pdas[7].0,
                signer,
            }
            .to_account_metas(None),
        }
    }

    fn get_config_pda() -> (Pubkey, u8) {
        Pubkey::find_program_address(&[CONFIG_ACCOUNT_SEED], &&jito_tip_payment::id())
    }

    fn seeded_config(
        tip_receiver: Pubkey,
        block_builder: Pubkey,
        block_builder_commission_pct: u64,
    ) -> Config {
        let tip_pdas = get_tip_pdas();
        Config {
            tip_receiver,
            block_builder,
            block_builder_commission_pct,
            bumps: InitBumps {
                config: get_config_pda().1,
                tip_payment_account_0: tip_pdas[0].1,
                tip_payment_account_1: tip_pdas[1].1,
                tip_payment_account_2: tip_pdas[2].1,
                tip_payment_account_3: tip_pdas[3].1,
                tip_payment_account_4: tip_pdas[4].1,
                tip_payment_account_5: tip_pdas[5].1,
                tip_payment_account_6: tip_pdas[6].1,
                tip_payment_account_7: tip_pdas[7].1,
            },
        }
    }

    fn change_block_builder_ix(
        tip_receiver: Pubkey,
        old_block_builder: Pubkey,
        new_block_builder: Pubkey,
        block_builder_commission: u64,
        signer: Pubkey,
    ) -> Instruction {
        let tip_pdas = get_tip_pdas();
        Instruction {
            program_id: jito_tip_payment::id(),
            data: jito_tip_payment::instruction::ChangeBlockBuilder {
                block_builder_commission,
            }
            .data(),
            accounts: jito_tip_payment::accounts::ChangeBlockBuilder {
                config: get_config_pda().0,
                tip_receiver,
                old_block_builder,
                new_block_builder,
                tip_payment_account_0: tip_pdas[0].0,
                tip_payment_account_1: tip_pdas[1].0,
                tip_payment_account_2: tip_pdas[2].0,
                tip_payment_account_3: tip_pdas[3].0,
                tip_payment_account_4: tip_pdas[4].0,
                tip_payment_account_5: tip_pdas[5].0,
                tip_payment_account_6: tip_pdas[6].0,
                tip_payment_account_7: tip_pdas[7].0,
                signer,
            }
            .to_account_metas(None),
        }
    }

    #[tokio::test]
    async fn test_change_block_builder_allowlist() {
        let ProgramTestContext {
            mut banks_client,
            last_blockhash,
            payer,
            ..
        } = get_test(&[]).await;
        initialize_program(&mut banks_client, &payer, last_blockhash).await;

        let (builder, allowed_commission) = ALLOWED_BLOCK_BUILDERS[0];

        for new_block_builder in [payer.pubkey(), Pubkey::new_unique()] {
            for commission in [allowed_commission, 100] {
                let tx = Transaction::new_signed_with_payer(
                    &[change_block_builder_ix(
                        payer.pubkey(),
                        payer.pubkey(),
                        new_block_builder,
                        commission,
                        payer.pubkey(),
                    )],
                    Some(&payer.pubkey()),
                    &[&payer],
                    last_blockhash,
                );
                let err = banks_client.process_transaction(tx).await.unwrap_err();
                assert_eq!(
                    err.unwrap(),
                    TransactionError::InstructionError(
                        0,
                        InstructionError::Custom(
                            ERROR_CODE_OFFSET + TipPaymentError::InvalidBlockBuilder as u32
                        )
                    )
                );
            }
        }

        for commission in [0, 2, 4, 100] {
            let tx = Transaction::new_signed_with_payer(
                &[change_block_builder_ix(
                    payer.pubkey(),
                    payer.pubkey(),
                    builder,
                    commission,
                    payer.pubkey(),
                )],
                Some(&payer.pubkey()),
                &[&payer],
                last_blockhash,
            );
            let err = banks_client.process_transaction(tx).await.unwrap_err();
            assert_eq!(
                err.unwrap(),
                TransactionError::InstructionError(
                    0,
                    InstructionError::Custom(
                        ERROR_CODE_OFFSET + TipPaymentError::InvalidFee as u32
                    )
                )
            );
        }

        banks_client
            .process_transaction_with_commitment(
                Transaction::new_signed_with_payer(
                    &[change_block_builder_ix(
                        payer.pubkey(),
                        payer.pubkey(),
                        builder,
                        allowed_commission,
                        payer.pubkey(),
                    )],
                    Some(&payer.pubkey()),
                    &[&payer],
                    last_blockhash,
                ),
                CommitmentLevel::Processed,
            )
            .await
            .unwrap();

        let config = banks_client
            .get_account_with_commitment(get_config_pda().0, CommitmentLevel::Processed)
            .await
            .unwrap()
            .unwrap();
        let config = Config::try_deserialize(&mut config.data()).unwrap();
        assert_eq!(config.block_builder, builder);
        assert_eq!(config.block_builder_commission_pct, allowed_commission);
    }

    async fn initialize_program(banks_client: &mut BanksClient, payer: &Keypair, blockhash: Hash) {
        let config_pda_bump = get_config_pda();
        let tip_pdas = get_tip_pdas();
        let init_ix = Instruction {
            program_id: jito_tip_payment::id(),
            data: jito_tip_payment::instruction::Initialize {
                _bumps: InitBumps {
                    config: config_pda_bump.1,
                    tip_payment_account_0: tip_pdas[0].1,
                    tip_payment_account_1: tip_pdas[1].1,
                    tip_payment_account_2: tip_pdas[2].1,
                    tip_payment_account_3: tip_pdas[3].1,
                    tip_payment_account_4: tip_pdas[4].1,
                    tip_payment_account_5: tip_pdas[5].1,
                    tip_payment_account_6: tip_pdas[6].1,
                    tip_payment_account_7: tip_pdas[7].1,
                },
            }
            .data(),
            accounts: jito_tip_payment::accounts::Initialize {
                config: config_pda_bump.0,
                tip_payment_account_0: tip_pdas[0].0,
                tip_payment_account_1: tip_pdas[1].0,
                tip_payment_account_2: tip_pdas[2].0,
                tip_payment_account_3: tip_pdas[3].0,
                tip_payment_account_4: tip_pdas[4].0,
                tip_payment_account_5: tip_pdas[5].0,
                tip_payment_account_6: tip_pdas[6].0,
                tip_payment_account_7: tip_pdas[7].0,
                system_program: system_program::id(),
                payer: payer.pubkey(),
            }
            .to_account_metas(None),
        };

        let tx = Transaction::new_signed_with_payer(
            &[init_ix],
            Some(&payer.pubkey()),
            &[&payer],
            blockhash,
        );
        banks_client
            .process_transaction_with_commitment(tx, CommitmentLevel::Processed)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn test_init_ok() {
        let ProgramTestContext {
            mut banks_client,
            last_blockhash,
            payer,
            ..
        } = get_test(&[]).await;

        initialize_program(&mut banks_client, &payer, last_blockhash).await;

        for (pda, _) in get_tip_pdas() {
            let account = banks_client
                .get_account_with_commitment(pda, CommitmentLevel::Processed)
                .await
                .unwrap()
                .unwrap();
            TipPaymentAccount::try_deserialize(&mut account.data.as_slice()).unwrap();
        }
    }

    #[tokio::test]
    async fn test_change_tip_receiver_different_tip_receiver_fails() {
        let ProgramTestContext {
            mut banks_client,
            last_blockhash,
            payer,
            ..
        } = get_test(&[]).await;

        initialize_program(&mut banks_client, &payer, last_blockhash).await;

        let config_pda = get_config_pda();
        let tip_pdas = get_tip_pdas();

        let change_tip_receiver_ix = Instruction {
            program_id: jito_tip_payment::id(),
            data: jito_tip_payment::instruction::ChangeTipReceiver {}.data(),
            accounts: jito_tip_payment::accounts::ChangeTipReceiver {
                config: config_pda.0,
                old_tip_receiver: Pubkey::new_unique(), // bad tip receiver
                new_tip_receiver: Pubkey::new_unique(),
                block_builder: payer.pubkey(),
                tip_payment_account_0: tip_pdas[0].0,
                tip_payment_account_1: tip_pdas[1].0,
                tip_payment_account_2: tip_pdas[2].0,
                tip_payment_account_3: tip_pdas[3].0,
                tip_payment_account_4: tip_pdas[4].0,
                tip_payment_account_5: tip_pdas[5].0,
                tip_payment_account_6: tip_pdas[6].0,
                tip_payment_account_7: tip_pdas[7].0,
                signer: payer.pubkey(),
            }
            .to_account_metas(None),
        };
        let tx = Transaction::new_signed_with_payer(
            &[change_tip_receiver_ix],
            Some(&payer.pubkey()),
            &[&payer],
            last_blockhash,
        );
        let err = banks_client.process_transaction(tx).await.unwrap_err();
        assert_eq!(
            err.unwrap(),
            TransactionError::InstructionError(
                0,
                InstructionError::Custom(ErrorCode::ConstraintRaw as u32)
            )
        );
    }

    #[tokio::test]
    async fn test_change_tip_receiver_different_block_builder_fails() {
        let ProgramTestContext {
            mut banks_client,
            last_blockhash,
            payer,
            ..
        } = get_test(&[]).await;

        initialize_program(&mut banks_client, &payer, last_blockhash).await;

        let config_pda = get_config_pda();
        let tip_pdas = get_tip_pdas();

        let change_tip_receiver_ix = Instruction {
            program_id: jito_tip_payment::id(),
            data: jito_tip_payment::instruction::ChangeTipReceiver {}.data(),
            accounts: jito_tip_payment::accounts::ChangeTipReceiver {
                config: config_pda.0,
                old_tip_receiver: payer.pubkey(),
                new_tip_receiver: Pubkey::new_unique(),
                block_builder: Pubkey::new_unique(), // bad block builder
                tip_payment_account_0: tip_pdas[0].0,
                tip_payment_account_1: tip_pdas[1].0,
                tip_payment_account_2: tip_pdas[2].0,
                tip_payment_account_3: tip_pdas[3].0,
                tip_payment_account_4: tip_pdas[4].0,
                tip_payment_account_5: tip_pdas[5].0,
                tip_payment_account_6: tip_pdas[6].0,
                tip_payment_account_7: tip_pdas[7].0,
                signer: payer.pubkey(),
            }
            .to_account_metas(None),
        };
        let tx = Transaction::new_signed_with_payer(
            &[change_tip_receiver_ix],
            Some(&payer.pubkey()),
            &[&payer],
            last_blockhash,
        );
        let err = banks_client.process_transaction(tx).await.unwrap_err();
        assert_eq!(
            err.unwrap(),
            TransactionError::InstructionError(
                0,
                InstructionError::Custom(ErrorCode::ConstraintRaw as u32)
            )
        );
    }

    #[tokio::test]
    async fn test_change_block_builder_different_block_builder_fails() {
        let ProgramTestContext {
            mut banks_client,
            last_blockhash,
            payer,
            ..
        } = get_test(&[]).await;

        initialize_program(&mut banks_client, &payer, last_blockhash).await;

        let config_pda = get_config_pda();
        let tip_pdas = get_tip_pdas();

        let change_block_builder_ix = Instruction {
            program_id: jito_tip_payment::id(),
            data: jito_tip_payment::instruction::ChangeBlockBuilder {
                block_builder_commission: 0,
            }
            .data(),
            accounts: jito_tip_payment::accounts::ChangeBlockBuilder {
                config: config_pda.0,
                tip_receiver: payer.pubkey(),
                old_block_builder: Pubkey::new_unique(), // bad block builder
                new_block_builder: Pubkey::new_unique(),
                tip_payment_account_0: tip_pdas[0].0,
                tip_payment_account_1: tip_pdas[1].0,
                tip_payment_account_2: tip_pdas[2].0,
                tip_payment_account_3: tip_pdas[3].0,
                tip_payment_account_4: tip_pdas[4].0,
                tip_payment_account_5: tip_pdas[5].0,
                tip_payment_account_6: tip_pdas[6].0,
                tip_payment_account_7: tip_pdas[7].0,
                signer: payer.pubkey(),
            }
            .to_account_metas(None),
        };
        let tx = Transaction::new_signed_with_payer(
            &[change_block_builder_ix],
            Some(&payer.pubkey()),
            &[&payer],
            last_blockhash,
        );
        let err = banks_client.process_transaction(tx).await.unwrap_err();
        assert_eq!(
            err.unwrap(),
            TransactionError::InstructionError(
                0,
                InstructionError::Custom(ErrorCode::ConstraintRaw as u32)
            )
        );
    }

    #[tokio::test]
    async fn test_change_block_builder_different_tip_receiver_fails() {
        let ProgramTestContext {
            mut banks_client,
            last_blockhash,
            payer,
            ..
        } = get_test(&[]).await;

        initialize_program(&mut banks_client, &payer, last_blockhash).await;

        let config_pda = get_config_pda();
        let tip_pdas = get_tip_pdas();

        let change_block_builder_ix = Instruction {
            program_id: jito_tip_payment::id(),
            data: jito_tip_payment::instruction::ChangeBlockBuilder {
                block_builder_commission: 0,
            }
            .data(),
            accounts: jito_tip_payment::accounts::ChangeBlockBuilder {
                config: config_pda.0,
                tip_receiver: Pubkey::new_unique(), // bad tip receiver
                old_block_builder: payer.pubkey(),
                new_block_builder: Pubkey::new_unique(),
                tip_payment_account_0: tip_pdas[0].0,
                tip_payment_account_1: tip_pdas[1].0,
                tip_payment_account_2: tip_pdas[2].0,
                tip_payment_account_3: tip_pdas[3].0,
                tip_payment_account_4: tip_pdas[4].0,
                tip_payment_account_5: tip_pdas[5].0,
                tip_payment_account_6: tip_pdas[6].0,
                tip_payment_account_7: tip_pdas[7].0,
                signer: payer.pubkey(),
            }
            .to_account_metas(None),
        };
        let tx = Transaction::new_signed_with_payer(
            &[change_block_builder_ix],
            Some(&payer.pubkey()),
            &[&payer],
            last_blockhash,
        );
        let err = banks_client.process_transaction(tx).await.unwrap_err();
        assert_eq!(
            err.unwrap(),
            TransactionError::InstructionError(
                0,
                InstructionError::Custom(ErrorCode::ConstraintRaw as u32)
            )
        );
    }

    #[tokio::test]
    async fn test_change_block_builder_bad_commission() {
        let ProgramTestContext {
            mut banks_client,
            last_blockhash,
            payer,
            ..
        } = get_test(&[]).await;

        initialize_program(&mut banks_client, &payer, last_blockhash).await;

        let config_pda = get_config_pda();
        let tip_pdas = get_tip_pdas();

        let change_block_builder_ix = Instruction {
            program_id: jito_tip_payment::id(),
            data: jito_tip_payment::instruction::ChangeBlockBuilder {
                block_builder_commission: 101,
            }
            .data(),
            accounts: jito_tip_payment::accounts::ChangeBlockBuilder {
                config: config_pda.0,
                tip_receiver: payer.pubkey(),
                old_block_builder: payer.pubkey(),
                new_block_builder: Pubkey::new_unique(),
                tip_payment_account_0: tip_pdas[0].0,
                tip_payment_account_1: tip_pdas[1].0,
                tip_payment_account_2: tip_pdas[2].0,
                tip_payment_account_3: tip_pdas[3].0,
                tip_payment_account_4: tip_pdas[4].0,
                tip_payment_account_5: tip_pdas[5].0,
                tip_payment_account_6: tip_pdas[6].0,
                tip_payment_account_7: tip_pdas[7].0,
                signer: payer.pubkey(),
            }
            .to_account_metas(None),
        };
        let tx = Transaction::new_signed_with_payer(
            &[change_block_builder_ix],
            Some(&payer.pubkey()),
            &[&payer],
            last_blockhash,
        );
        let err = banks_client.process_transaction(tx).await.unwrap_err();
        assert_eq!(
            err.unwrap(),
            TransactionError::InstructionError(0, InstructionError::Custom(6001))
        );
    }

    #[tokio::test]
    async fn test_change_tip_receiver_reserved_accounts() {
        let ProgramTestContext {
            mut banks_client,
            last_blockhash,
            payer,
            ..
        } = get_test(&[]).await;
        initialize_program(&mut banks_client, &payer, last_blockhash).await;

        let tip_pdas = get_tip_pdas();
        let config_pda = get_config_pda();

        for reserved_account in ReservedAccountKeys::all_keys_iter() {
            let change_tip_receiver_ix = Instruction {
                program_id: jito_tip_payment::id(),
                data: jito_tip_payment::instruction::ChangeTipReceiver {}.data(),
                accounts: jito_tip_payment::accounts::ChangeTipReceiver {
                    config: config_pda.0,
                    old_tip_receiver: payer.pubkey(),
                    new_tip_receiver: *reserved_account, // reserved account
                    block_builder: payer.pubkey(),
                    tip_payment_account_0: tip_pdas[0].0,
                    tip_payment_account_1: tip_pdas[1].0,
                    tip_payment_account_2: tip_pdas[2].0,
                    tip_payment_account_3: tip_pdas[3].0,
                    tip_payment_account_4: tip_pdas[4].0,
                    tip_payment_account_5: tip_pdas[5].0,
                    tip_payment_account_6: tip_pdas[6].0,
                    tip_payment_account_7: tip_pdas[7].0,
                    signer: payer.pubkey(),
                }
                .to_account_metas(None),
            };
            let tx = Transaction::new_signed_with_payer(
                &[change_tip_receiver_ix],
                Some(&payer.pubkey()),
                &[&payer],
                last_blockhash,
            );
            let err = banks_client
                .process_transaction(tx)
                .await
                .unwrap_err()
                .unwrap();
            assert_eq!(
                err,
                TransactionError::InstructionError(
                    0,
                    InstructionError::Custom(ErrorCode::ConstraintMut as u32) // reserved accounts are demoted to read lock
                )
            );
        }
    }

    #[tokio::test]
    async fn test_change_block_builder_reserved_accounts() {
        let ProgramTestContext {
            mut banks_client,
            last_blockhash,
            payer,
            ..
        } = get_test(&[]).await;
        initialize_program(&mut banks_client, &payer, last_blockhash).await;

        let tip_pdas = get_tip_pdas();
        let config_pda = get_config_pda();

        for reserved_account in ReservedAccountKeys::all_keys_iter() {
            let change_block_builder_ix = Instruction {
                program_id: jito_tip_payment::id(),
                data: jito_tip_payment::instruction::ChangeBlockBuilder {
                    block_builder_commission: 0,
                }
                .data(),
                accounts: jito_tip_payment::accounts::ChangeBlockBuilder {
                    config: config_pda.0,
                    tip_receiver: payer.pubkey(),
                    old_block_builder: payer.pubkey(),
                    new_block_builder: *reserved_account,
                    tip_payment_account_0: tip_pdas[0].0,
                    tip_payment_account_1: tip_pdas[1].0,
                    tip_payment_account_2: tip_pdas[2].0,
                    tip_payment_account_3: tip_pdas[3].0,
                    tip_payment_account_4: tip_pdas[4].0,
                    tip_payment_account_5: tip_pdas[5].0,
                    tip_payment_account_6: tip_pdas[6].0,
                    tip_payment_account_7: tip_pdas[7].0,
                    signer: payer.pubkey(),
                }
                .to_account_metas(None),
            };
            let tx = Transaction::new_signed_with_payer(
                &[change_block_builder_ix],
                Some(&payer.pubkey()),
                &[&payer],
                last_blockhash,
            );
            let err = banks_client
                .process_transaction(tx)
                .await
                .unwrap_err()
                .unwrap();
            assert_eq!(
                err,
                TransactionError::InstructionError(
                    0,
                    InstructionError::Custom(ErrorCode::ConstraintMut as u32) // reserved accounts are demoted to read locks
                )
            );
        }
    }

    #[tokio::test]
    async fn test_change_tip_receiver_to_tip_payment_program_demote_lock_fails() {
        let ProgramTestContext {
            mut banks_client,
            last_blockhash,
            payer,
            ..
        } = get_test(&[]).await;
        initialize_program(&mut banks_client, &payer, last_blockhash).await;

        let tip_pdas = get_tip_pdas();
        let config_pda = get_config_pda();

        let change_tip_receiver_ix = Instruction {
            program_id: jito_tip_payment::id(),
            data: jito_tip_payment::instruction::ChangeTipReceiver {}.data(),
            accounts: jito_tip_payment::accounts::ChangeTipReceiver {
                config: config_pda.0,
                old_tip_receiver: payer.pubkey(),
                new_tip_receiver: jito_tip_payment::id(), // demoted to read lock
                block_builder: payer.pubkey(),
                tip_payment_account_0: tip_pdas[0].0,
                tip_payment_account_1: tip_pdas[1].0,
                tip_payment_account_2: tip_pdas[2].0,
                tip_payment_account_3: tip_pdas[3].0,
                tip_payment_account_4: tip_pdas[4].0,
                tip_payment_account_5: tip_pdas[5].0,
                tip_payment_account_6: tip_pdas[6].0,
                tip_payment_account_7: tip_pdas[7].0,
                signer: payer.pubkey(),
            }
            .to_account_metas(None),
        };
        let tx = Transaction::new_signed_with_payer(
            &[change_tip_receiver_ix],
            Some(&payer.pubkey()),
            &[&payer],
            last_blockhash,
        );
        let err = banks_client.process_transaction(tx).await.unwrap_err();
        assert_eq!(
            err.unwrap(),
            TransactionError::InstructionError(
                0,
                InstructionError::Custom(ErrorCode::ConstraintMut as u32)
            )
        );
    }

    #[tokio::test]
    async fn test_change_tip_receiver_to_tip_payment_program_with_loader_fails() {
        let ProgramTestContext {
            mut banks_client,
            last_blockhash,
            payer,
            ..
        } = get_test(&[]).await;
        initialize_program(&mut banks_client, &payer, last_blockhash).await;

        let tip_pdas = get_tip_pdas();
        let config_pda = get_config_pda();

        let mut change_tip_receiver_ix = Instruction {
            program_id: jito_tip_payment::id(),
            data: jito_tip_payment::instruction::ChangeTipReceiver {}.data(),
            accounts: jito_tip_payment::accounts::ChangeTipReceiver {
                config: config_pda.0,
                old_tip_receiver: payer.pubkey(),
                new_tip_receiver: jito_tip_payment::id(),
                block_builder: payer.pubkey(),
                tip_payment_account_0: tip_pdas[0].0,
                tip_payment_account_1: tip_pdas[1].0,
                tip_payment_account_2: tip_pdas[2].0,
                tip_payment_account_3: tip_pdas[3].0,
                tip_payment_account_4: tip_pdas[4].0,
                tip_payment_account_5: tip_pdas[5].0,
                tip_payment_account_6: tip_pdas[6].0,
                tip_payment_account_7: tip_pdas[7].0,
                signer: payer.pubkey(),
            }
            .to_account_metas(None),
        };
        change_tip_receiver_ix
            .accounts
            .push(AccountMeta::new(bpf_loader_upgradeable::id(), false));
        let tx = Transaction::new_signed_with_payer(
            &[change_tip_receiver_ix],
            Some(&payer.pubkey()),
            &[&payer],
            last_blockhash,
        );
        let err = banks_client.process_transaction(tx).await.unwrap_err();
        assert_eq!(
            err.unwrap(),
            TransactionError::InstructionError(
                0,
                InstructionError::Custom(
                    ERROR_CODE_OFFSET + TipPaymentError::InvalidTipReceiver as u32
                )
            )
        );
    }

    #[tokio::test]
    async fn test_change_block_builder_to_tip_payment_program_demote_lock_fails() {
        let ProgramTestContext {
            mut banks_client,
            last_blockhash,
            payer,
            ..
        } = get_test(&[]).await;
        initialize_program(&mut banks_client, &payer, last_blockhash).await;

        let tip_pdas = get_tip_pdas();
        let config_pda = get_config_pda();

        let change_block_builder_ix = Instruction {
            program_id: jito_tip_payment::id(),
            data: jito_tip_payment::instruction::ChangeBlockBuilder {
                block_builder_commission: 0,
            }
            .data(),
            accounts: jito_tip_payment::accounts::ChangeBlockBuilder {
                config: config_pda.0,
                tip_receiver: payer.pubkey(),
                old_block_builder: payer.pubkey(),
                new_block_builder: jito_tip_payment::id(),
                tip_payment_account_0: tip_pdas[0].0,
                tip_payment_account_1: tip_pdas[1].0,
                tip_payment_account_2: tip_pdas[2].0,
                tip_payment_account_3: tip_pdas[3].0,
                tip_payment_account_4: tip_pdas[4].0,
                tip_payment_account_5: tip_pdas[5].0,
                tip_payment_account_6: tip_pdas[6].0,
                tip_payment_account_7: tip_pdas[7].0,
                signer: payer.pubkey(),
            }
            .to_account_metas(None),
        };
        let tx = Transaction::new_signed_with_payer(
            &[change_block_builder_ix],
            Some(&payer.pubkey()),
            &[&payer],
            last_blockhash,
        );
        let err = banks_client.process_transaction(tx).await.unwrap_err();
        assert_eq!(
            err.unwrap(),
            TransactionError::InstructionError(
                0,
                InstructionError::Custom(ErrorCode::ConstraintMut as u32)
            )
        );
    }

    #[tokio::test]
    async fn test_change_block_builder_to_tip_payment_program_with_loader_fails() {
        let ProgramTestContext {
            mut banks_client,
            last_blockhash,
            payer,
            ..
        } = get_test(&[]).await;
        initialize_program(&mut banks_client, &payer, last_blockhash).await;

        let tip_pdas = get_tip_pdas();
        let config_pda = get_config_pda();

        let mut change_block_builder_ix = Instruction {
            program_id: jito_tip_payment::id(),
            data: jito_tip_payment::instruction::ChangeBlockBuilder {
                block_builder_commission: 0,
            }
            .data(),
            accounts: jito_tip_payment::accounts::ChangeBlockBuilder {
                config: config_pda.0,
                tip_receiver: payer.pubkey(),
                old_block_builder: payer.pubkey(),
                new_block_builder: jito_tip_payment::id(),
                tip_payment_account_0: tip_pdas[0].0,
                tip_payment_account_1: tip_pdas[1].0,
                tip_payment_account_2: tip_pdas[2].0,
                tip_payment_account_3: tip_pdas[3].0,
                tip_payment_account_4: tip_pdas[4].0,
                tip_payment_account_5: tip_pdas[5].0,
                tip_payment_account_6: tip_pdas[6].0,
                tip_payment_account_7: tip_pdas[7].0,
                signer: payer.pubkey(),
            }
            .to_account_metas(None),
        };
        change_block_builder_ix
            .accounts
            .push(AccountMeta::new(bpf_loader_upgradeable::id(), false));
        let tx = Transaction::new_signed_with_payer(
            &[change_block_builder_ix],
            Some(&payer.pubkey()),
            &[&payer],
            last_blockhash,
        );
        let err = banks_client.process_transaction(tx).await.unwrap_err();
        assert_eq!(
            err.unwrap(),
            TransactionError::InstructionError(
                0,
                InstructionError::Custom(
                    ERROR_CODE_OFFSET + TipPaymentError::InvalidBlockBuilder as u32
                )
            )
        );
    }

    #[tokio::test]
    async fn test_change_block_builder_below_rent_exempt_block_builder_ok() {
        let tip_receiver = Pubkey::new_unique();
        let old_block_builder = Pubkey::new_unique();
        let initial_accounts =
            get_initial_accounts(seeded_config(tip_receiver, old_block_builder, 100));
        let ProgramTestContext {
            banks_client,
            last_blockhash,
            payer,
            ..
        } = get_test(&initial_accounts).await;

        let config_pda = get_config_pda();
        let tip_pdas = get_tip_pdas();

        banks_client
            .process_transaction_with_commitment(
                Transaction::new_signed_with_payer(
                    &[transfer(&payer.pubkey(), &tip_pdas[1].0, 1)],
                    Some(&payer.pubkey()),
                    &[&payer],
                    last_blockhash,
                ),
                CommitmentLevel::Processed,
            )
            .await
            .unwrap();

        let mut tip_pda_balances_before = vec![];
        for (pubkey, _) in &tip_pdas {
            tip_pda_balances_before.push(
                banks_client
                    .get_account_with_commitment(*pubkey, CommitmentLevel::Processed)
                    .await
                    .unwrap()
                    .unwrap()
                    .lamports,
            );
        }

        let (new_block_builder, commission) = ALLOWED_BLOCK_BUILDERS[0];
        let tx = Transaction::new_signed_with_payer(
            &[change_block_builder_ix(
                tip_receiver,
                old_block_builder,
                new_block_builder,
                commission,
                payer.pubkey(),
            )],
            Some(&payer.pubkey()),
            &[&payer],
            last_blockhash,
        );
        banks_client
            .process_transaction_with_commitment(tx, CommitmentLevel::Processed)
            .await
            .unwrap();

        let config_account_after = banks_client
            .get_account_with_commitment(config_pda.0, CommitmentLevel::Processed)
            .await
            .unwrap()
            .unwrap();
        let config_account_after =
            Config::try_deserialize(&mut config_account_after.data()).unwrap();
        assert_eq!(config_account_after.block_builder, new_block_builder);

        // assert nothing transferred
        assert!(banks_client
            .get_account_with_commitment(old_block_builder, CommitmentLevel::Processed)
            .await
            .unwrap()
            .is_none());
        assert!(banks_client
            .get_account_with_commitment(new_block_builder, CommitmentLevel::Processed)
            .await
            .unwrap()
            .is_none());

        let mut tip_pda_balances_after = vec![];
        for (pubkey, _) in &tip_pdas {
            tip_pda_balances_after.push(
                banks_client
                    .get_account_with_commitment(*pubkey, CommitmentLevel::Processed)
                    .await
                    .unwrap()
                    .unwrap()
                    .lamports,
            );
        }

        assert_eq!(
            tip_pda_balances_after.iter().sum::<u64>(),
            tip_pda_balances_before.iter().sum::<u64>()
        );

        // make sure the lamports moved to tip pda 0
        assert_eq!(tip_pda_balances_after[0] - tip_pda_balances_before[0], 1);
        assert_eq!(tip_pda_balances_before[1] - tip_pda_balances_after[1], 1);
    }

    #[tokio::test]
    async fn test_change_block_builder_below_rent_exempt_tip_receiver() {
        // tip distribution account that 1 lamport can't make rent exempt
        let tda_lamports = Rent::default().minimum_balance(TipDistributionAccount::SIZE) - 2;
        let (
            ProgramTestContext {
                mut banks_client,
                last_blockhash,
                payer,
                ..
            },
            new_tip_receiver,
        ) = get_test_with_tda_lamports(&[], Some(tda_lamports)).await;
        initialize_program(&mut banks_client, &payer, last_blockhash).await;

        let config_pda = get_config_pda();
        let tip_pdas = get_tip_pdas();

        // set the tip receiver and transfer 1 lamport to the tip pda 1
        banks_client
            .process_transaction_with_commitment(
                Transaction::new_signed_with_payer(
                    &[
                        Instruction {
                            program_id: jito_tip_payment::id(),
                            data: jito_tip_payment::instruction::ChangeTipReceiver {}.data(),
                            accounts: jito_tip_payment::accounts::ChangeTipReceiver {
                                config: config_pda.0,
                                old_tip_receiver: payer.pubkey(),
                                new_tip_receiver,
                                block_builder: payer.pubkey(),
                                tip_payment_account_0: tip_pdas[0].0,
                                tip_payment_account_1: tip_pdas[1].0,
                                tip_payment_account_2: tip_pdas[2].0,
                                tip_payment_account_3: tip_pdas[3].0,
                                tip_payment_account_4: tip_pdas[4].0,
                                tip_payment_account_5: tip_pdas[5].0,
                                tip_payment_account_6: tip_pdas[6].0,
                                tip_payment_account_7: tip_pdas[7].0,
                                signer: payer.pubkey(),
                            }
                            .to_account_metas(None),
                        },
                        transfer(&payer.pubkey(), &tip_pdas[1].0, 1),
                    ],
                    Some(&payer.pubkey()),
                    &[&payer],
                    last_blockhash,
                ),
                CommitmentLevel::Processed,
            )
            .await
            .unwrap();

        let mut tip_pda_balances_before = vec![];
        for (pubkey, _) in &tip_pdas {
            tip_pda_balances_before.push(
                banks_client
                    .get_account_with_commitment(*pubkey, CommitmentLevel::Processed)
                    .await
                    .unwrap()
                    .unwrap()
                    .lamports,
            );
        }

        banks_client
            .process_transaction_with_commitment(
                Transaction::new_signed_with_payer(
                    &[Instruction {
                        program_id: jito_tip_payment::id(),
                        data: jito_tip_payment::instruction::ChangeBlockBuilder {
                            block_builder_commission: ALLOWED_BLOCK_BUILDERS[0].1,
                        }
                        .data(),
                        accounts: jito_tip_payment::accounts::ChangeBlockBuilder {
                            config: config_pda.0,
                            tip_receiver: new_tip_receiver,
                            old_block_builder: payer.pubkey(),
                            new_block_builder: ALLOWED_BLOCK_BUILDERS[0].0,
                            tip_payment_account_0: tip_pdas[0].0,
                            tip_payment_account_1: tip_pdas[1].0,
                            tip_payment_account_2: tip_pdas[2].0,
                            tip_payment_account_3: tip_pdas[3].0,
                            tip_payment_account_4: tip_pdas[4].0,
                            tip_payment_account_5: tip_pdas[5].0,
                            tip_payment_account_6: tip_pdas[6].0,
                            tip_payment_account_7: tip_pdas[7].0,
                            signer: payer.pubkey(),
                        }
                        .to_account_metas(None),
                    }],
                    Some(&payer.pubkey()),
                    &[&payer],
                    last_blockhash,
                ),
                CommitmentLevel::Processed,
            )
            .await
            .unwrap();

        // assert nothing transferred to the new tip receiver
        assert_eq!(
            banks_client
                .get_account_with_commitment(new_tip_receiver, CommitmentLevel::Processed)
                .await
                .unwrap()
                .unwrap()
                .lamports,
            tda_lamports
        );

        let mut tip_pda_balances_after = vec![];
        for (pubkey, _) in &tip_pdas {
            tip_pda_balances_after.push(
                banks_client
                    .get_account_with_commitment(*pubkey, CommitmentLevel::Processed)
                    .await
                    .unwrap()
                    .unwrap()
                    .lamports,
            );
        }

        assert_eq!(
            tip_pda_balances_after.iter().sum::<u64>(),
            tip_pda_balances_before.iter().sum::<u64>()
        );

        // make sure the lamports moved to tip pda 0
        assert_eq!(tip_pda_balances_after[0] - tip_pda_balances_before[0], 1);
        assert_eq!(tip_pda_balances_before[1] - tip_pda_balances_after[1], 1);
    }

    #[tokio::test]
    async fn test_change_tip_receiver_below_rent_exempt_tip_receiver() {
        // tip distribution account that 1 lamport can't make rent exempt
        let tda_lamports = Rent::default().minimum_balance(TipDistributionAccount::SIZE) - 2;
        let (mut context, new_tip_receiver) =
            get_test_with_tda_lamports(&[], Some(tda_lamports)).await;
        let epoch = current_epoch(&mut context.banks_client).await;
        let (next_tip_receiver, next_tda) = tip_distribution_account(epoch, false);
        context.set_account(&next_tip_receiver, &next_tda.into());
        let ProgramTestContext {
            mut banks_client,
            last_blockhash,
            payer,
            ..
        } = context;
        initialize_program(&mut banks_client, &payer, last_blockhash).await;

        let config_pda = get_config_pda();
        let tip_pdas = get_tip_pdas();

        // set the tip receiver and transfer 1 lamport to the tip pda 1
        banks_client
            .process_transaction_with_commitment(
                Transaction::new_signed_with_payer(
                    &[
                        Instruction {
                            program_id: jito_tip_payment::id(),
                            data: jito_tip_payment::instruction::ChangeTipReceiver {}.data(),
                            accounts: jito_tip_payment::accounts::ChangeTipReceiver {
                                config: config_pda.0,
                                old_tip_receiver: payer.pubkey(),
                                new_tip_receiver,
                                block_builder: payer.pubkey(),
                                tip_payment_account_0: tip_pdas[0].0,
                                tip_payment_account_1: tip_pdas[1].0,
                                tip_payment_account_2: tip_pdas[2].0,
                                tip_payment_account_3: tip_pdas[3].0,
                                tip_payment_account_4: tip_pdas[4].0,
                                tip_payment_account_5: tip_pdas[5].0,
                                tip_payment_account_6: tip_pdas[6].0,
                                tip_payment_account_7: tip_pdas[7].0,
                                signer: payer.pubkey(),
                            }
                            .to_account_metas(None),
                        },
                        transfer(&payer.pubkey(), &tip_pdas[1].0, 1),
                    ],
                    Some(&payer.pubkey()),
                    &[&payer],
                    last_blockhash,
                ),
                CommitmentLevel::Processed,
            )
            .await
            .unwrap();

        let mut tip_pda_balances_before = vec![];
        for (pubkey, _) in &tip_pdas {
            tip_pda_balances_before.push(
                banks_client
                    .get_account_with_commitment(*pubkey, CommitmentLevel::Processed)
                    .await
                    .unwrap()
                    .unwrap()
                    .lamports,
            );
        }

        banks_client
            .process_transaction_with_commitment(
                Transaction::new_signed_with_payer(
                    &[Instruction {
                        program_id: jito_tip_payment::id(),
                        data: jito_tip_payment::instruction::ChangeTipReceiver {}.data(),
                        accounts: jito_tip_payment::accounts::ChangeTipReceiver {
                            config: config_pda.0,
                            old_tip_receiver: new_tip_receiver,
                            new_tip_receiver: next_tip_receiver,
                            block_builder: payer.pubkey(),
                            tip_payment_account_0: tip_pdas[0].0,
                            tip_payment_account_1: tip_pdas[1].0,
                            tip_payment_account_2: tip_pdas[2].0,
                            tip_payment_account_3: tip_pdas[3].0,
                            tip_payment_account_4: tip_pdas[4].0,
                            tip_payment_account_5: tip_pdas[5].0,
                            tip_payment_account_6: tip_pdas[6].0,
                            tip_payment_account_7: tip_pdas[7].0,
                            signer: payer.pubkey(),
                        }
                        .to_account_metas(None),
                    }],
                    Some(&payer.pubkey()),
                    &[&payer],
                    last_blockhash,
                ),
                CommitmentLevel::Processed,
            )
            .await
            .unwrap();

        // assert nothing transferred to the new tip receiver
        assert_eq!(
            banks_client
                .get_account_with_commitment(new_tip_receiver, CommitmentLevel::Processed)
                .await
                .unwrap()
                .unwrap()
                .lamports,
            tda_lamports
        );

        let mut tip_pda_balances_after = vec![];
        for (pubkey, _) in &tip_pdas {
            tip_pda_balances_after.push(
                banks_client
                    .get_account_with_commitment(*pubkey, CommitmentLevel::Processed)
                    .await
                    .unwrap()
                    .unwrap()
                    .lamports,
            );
        }

        assert_eq!(
            tip_pda_balances_after.iter().sum::<u64>(),
            tip_pda_balances_before.iter().sum::<u64>()
        );

        // make sure the lamports moved to tip pda 0
        assert_eq!(tip_pda_balances_after[0] - tip_pda_balances_before[0], 1);
        assert_eq!(tip_pda_balances_before[1] - tip_pda_balances_after[1], 1);
    }

    #[tokio::test]
    async fn test_change_tip_receiver_below_rent_exempt_block_builder() {
        let tip_receiver = Pubkey::new_unique();
        let new_block_builder = Pubkey::new_unique();
        let initial_accounts =
            get_initial_accounts(seeded_config(tip_receiver, new_block_builder, 100));
        let (
            ProgramTestContext {
                banks_client,
                last_blockhash,
                payer,
                ..
            },
            new_tip_receiver,
        ) = get_test_with_tda(&initial_accounts).await;

        let config_pda = get_config_pda();
        let tip_pdas = get_tip_pdas();

        banks_client
            .process_transaction_with_commitment(
                Transaction::new_signed_with_payer(
                    &[transfer(&payer.pubkey(), &tip_pdas[1].0, 1)],
                    Some(&payer.pubkey()),
                    &[&payer],
                    last_blockhash,
                ),
                CommitmentLevel::Processed,
            )
            .await
            .unwrap();

        let mut tip_pda_balances_before = vec![];
        for (pubkey, _) in &tip_pdas {
            tip_pda_balances_before.push(
                banks_client
                    .get_account_with_commitment(*pubkey, CommitmentLevel::Processed)
                    .await
                    .unwrap()
                    .unwrap()
                    .lamports,
            );
        }

        banks_client
            .process_transaction_with_commitment(
                Transaction::new_signed_with_payer(
                    &[Instruction {
                        program_id: jito_tip_payment::id(),
                        data: jito_tip_payment::instruction::ChangeTipReceiver {}.data(),
                        accounts: jito_tip_payment::accounts::ChangeTipReceiver {
                            config: config_pda.0,
                            old_tip_receiver: tip_receiver,
                            new_tip_receiver,
                            block_builder: new_block_builder,
                            tip_payment_account_0: tip_pdas[0].0,
                            tip_payment_account_1: tip_pdas[1].0,
                            tip_payment_account_2: tip_pdas[2].0,
                            tip_payment_account_3: tip_pdas[3].0,
                            tip_payment_account_4: tip_pdas[4].0,
                            tip_payment_account_5: tip_pdas[5].0,
                            tip_payment_account_6: tip_pdas[6].0,
                            tip_payment_account_7: tip_pdas[7].0,
                            signer: payer.pubkey(),
                        }
                        .to_account_metas(None),
                    }],
                    Some(&payer.pubkey()),
                    &[&payer],
                    last_blockhash,
                ),
                CommitmentLevel::Processed,
            )
            .await
            .unwrap();

        // assert nothing transferred to the block builder
        assert!(banks_client
            .get_account_with_commitment(new_block_builder, CommitmentLevel::Processed)
            .await
            .unwrap()
            .is_none());

        let mut tip_pda_balances_after = vec![];
        for (pubkey, _) in &tip_pdas {
            tip_pda_balances_after.push(
                banks_client
                    .get_account_with_commitment(*pubkey, CommitmentLevel::Processed)
                    .await
                    .unwrap()
                    .unwrap()
                    .lamports,
            );
        }

        assert_eq!(
            tip_pda_balances_after.iter().sum::<u64>(),
            tip_pda_balances_before.iter().sum::<u64>()
        );

        // make sure the lamports moved to tip pda 0
        assert_eq!(tip_pda_balances_after[0] - tip_pda_balances_before[0], 1);
        assert_eq!(tip_pda_balances_before[1] - tip_pda_balances_after[1], 1);
    }

    #[tokio::test]
    async fn test_fees_bias_tip_receiver() {
        let new_block_builder = Pubkey::new_unique();
        let (new_tip_receiver, tda) = tip_distribution_account(0, false);
        let tda_lamports = tda.lamports;
        let mut initial_accounts =
            get_initial_accounts(seeded_config(new_tip_receiver, new_block_builder, 50));
        initial_accounts.push((new_tip_receiver, tda));
        let ProgramTestContext {
            mut banks_client,
            last_blockhash,
            payer,
            ..
        } = get_test(&initial_accounts).await;
        assert_eq!(current_epoch(&mut banks_client).await, 0);

        let config_pda = get_config_pda();
        let tip_pdas = get_tip_pdas();

        banks_client
            .process_transaction_with_commitment(
                Transaction::new_signed_with_payer(
                    &[
                        transfer(&payer.pubkey(), &tip_pdas[1].0, 333_333_333),
                        Instruction {
                            program_id: jito_tip_payment::id(),
                            data: jito_tip_payment::instruction::ChangeTipReceiver {}.data(),
                            accounts: jito_tip_payment::accounts::ChangeTipReceiver {
                                config: config_pda.0,
                                old_tip_receiver: new_tip_receiver,
                                new_tip_receiver,
                                block_builder: new_block_builder,
                                tip_payment_account_0: tip_pdas[0].0,
                                tip_payment_account_1: tip_pdas[1].0,
                                tip_payment_account_2: tip_pdas[2].0,
                                tip_payment_account_3: tip_pdas[3].0,
                                tip_payment_account_4: tip_pdas[4].0,
                                tip_payment_account_5: tip_pdas[5].0,
                                tip_payment_account_6: tip_pdas[6].0,
                                tip_payment_account_7: tip_pdas[7].0,
                                signer: payer.pubkey(),
                            }
                            .to_account_metas(None),
                        },
                    ],
                    Some(&payer.pubkey()),
                    &[&payer],
                    last_blockhash,
                ),
                CommitmentLevel::Processed,
            )
            .await
            .unwrap();

        let block_builder_balance = banks_client
            .get_account_with_commitment(new_block_builder, CommitmentLevel::Processed)
            .await
            .unwrap()
            .unwrap()
            .lamports;
        let new_tip_receiver_balance = banks_client
            .get_account_with_commitment(new_tip_receiver, CommitmentLevel::Processed)
            .await
            .unwrap()
            .unwrap()
            .lamports;

        assert_eq!(block_builder_balance, 166_666_666);
        assert_eq!(new_tip_receiver_balance - tda_lamports, 166_666_667);
    }

    fn get_initial_accounts(config: Config) -> Vec<(Pubkey, Account)> {
        let config_data = borsh::to_vec(&config).unwrap();
        let mut serialized_config = Vec::with_capacity(8 + config_data.len());
        serialized_config.extend_from_slice(&Config::DISCRIMINATOR);
        serialized_config.extend_from_slice(&config_data);
        let (config_pubkey, _config_bump) =
            Pubkey::find_program_address(&[&CONFIG_ACCOUNT_SEED], &jito_tip_payment::id());

        let tpas = get_tip_pdas();
        let mut tpa_data = Vec::with_capacity(8);
        tpa_data.extend_from_slice(TipPaymentAccount::DISCRIMINATOR);
        let initial_accounts = vec![
            (
                config_pubkey,
                Account {
                    lamports: Rent::default().minimum_balance(serialized_config.len()),
                    data: serialized_config,
                    owner: jito_tip_payment::id(),
                    executable: false,
                    rent_epoch: u64::MAX,
                },
            ),
            (
                tpas[0].0,
                Account {
                    lamports: Rent::default().minimum_balance(8),
                    data: tpa_data.clone(),
                    owner: jito_tip_payment::id(),
                    executable: false,
                    rent_epoch: u64::MAX,
                },
            ),
            (
                tpas[1].0,
                Account {
                    lamports: Rent::default().minimum_balance(8),
                    data: tpa_data.clone(),
                    owner: jito_tip_payment::id(),
                    executable: false,
                    rent_epoch: u64::MAX,
                },
            ),
            (
                tpas[2].0,
                Account {
                    lamports: Rent::default().minimum_balance(8),
                    data: tpa_data.clone(),
                    owner: jito_tip_payment::id(),
                    executable: false,
                    rent_epoch: u64::MAX,
                },
            ),
            (
                tpas[3].0,
                Account {
                    lamports: Rent::default().minimum_balance(8),
                    data: tpa_data.clone(),
                    owner: jito_tip_payment::id(),
                    executable: false,
                    rent_epoch: u64::MAX,
                },
            ),
            (
                tpas[4].0,
                Account {
                    lamports: Rent::default().minimum_balance(8),
                    data: tpa_data.clone(),
                    owner: jito_tip_payment::id(),
                    executable: false,
                    rent_epoch: u64::MAX,
                },
            ),
            (
                tpas[5].0,
                Account {
                    lamports: Rent::default().minimum_balance(8),
                    data: tpa_data.clone(),
                    owner: jito_tip_payment::id(),
                    executable: false,
                    rent_epoch: u64::MAX,
                },
            ),
            (
                tpas[6].0,
                Account {
                    lamports: Rent::default().minimum_balance(8),
                    data: tpa_data.clone(),
                    owner: jito_tip_payment::id(),
                    executable: false,
                    rent_epoch: u64::MAX,
                },
            ),
            (
                tpas[7].0,
                Account {
                    lamports: Rent::default().minimum_balance(8),
                    data: tpa_data,
                    owner: jito_tip_payment::id(),
                    executable: false,
                    rent_epoch: u64::MAX,
                },
            ),
        ];

        initial_accounts
    }

    #[tokio::test]
    async fn test_change_tip_receiver_pay_tip_receiver_program() {
        let (config_pubkey, config_bump) =
            Pubkey::find_program_address(&[&CONFIG_ACCOUNT_SEED], &jito_tip_payment::id());
        let tip_pdas = get_tip_pdas();

        let block_builder = Keypair::new();
        let config = Config {
            tip_receiver: jito_tip_distribution::id(),
            block_builder: block_builder.pubkey(),
            block_builder_commission_pct: 50,
            bumps: InitBumps {
                config: config_bump,
                tip_payment_account_0: tip_pdas[0].1,
                tip_payment_account_1: tip_pdas[1].1,
                tip_payment_account_2: tip_pdas[2].1,
                tip_payment_account_3: tip_pdas[3].1,
                tip_payment_account_4: tip_pdas[4].1,
                tip_payment_account_5: tip_pdas[5].1,
                tip_payment_account_6: tip_pdas[6].1,
                tip_payment_account_7: tip_pdas[7].1,
            },
        };
        let initial_accounts = get_initial_accounts(config);

        let (
            ProgramTestContext {
                banks_client,
                last_blockhash,
                payer,
                ..
            },
            new_tip_receiver,
        ) = get_test_with_tda(&initial_accounts).await;

        let program_before = banks_client
            .get_account_with_commitment(jito_tip_distribution::id(), CommitmentLevel::Processed)
            .await
            .unwrap()
            .unwrap();

        banks_client
            .process_transaction_with_commitment(
                Transaction::new_signed_with_payer(
                    &[
                        transfer(&payer.pubkey(), &tip_pdas[1].0, 1_000_000),
                        Instruction {
                            program_id: jito_tip_payment::id(),
                            data: jito_tip_payment::instruction::ChangeTipReceiver {}.data(),
                            accounts: jito_tip_payment::accounts::ChangeTipReceiver {
                                config: config_pubkey,
                                old_tip_receiver: jito_tip_distribution::id(),
                                new_tip_receiver,
                                block_builder: block_builder.pubkey(),
                                tip_payment_account_0: tip_pdas[0].0,
                                tip_payment_account_1: tip_pdas[1].0,
                                tip_payment_account_2: tip_pdas[2].0,
                                tip_payment_account_3: tip_pdas[3].0,
                                tip_payment_account_4: tip_pdas[4].0,
                                tip_payment_account_5: tip_pdas[5].0,
                                tip_payment_account_6: tip_pdas[6].0,
                                tip_payment_account_7: tip_pdas[7].0,
                                signer: payer.pubkey(),
                            }
                            .to_account_metas(None),
                        },
                    ],
                    Some(&payer.pubkey()),
                    &[&payer],
                    last_blockhash,
                ),
                CommitmentLevel::Processed,
            )
            .await
            .unwrap();

        let program_after = banks_client
            .get_account_with_commitment(jito_tip_distribution::id(), CommitmentLevel::Processed)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(program_after.lamports - program_before.lamports, 0);
    }

    #[tokio::test]
    async fn test_change_tip_receiver_pay_block_builder_program() {
        let (config_pubkey, config_bump) =
            Pubkey::find_program_address(&[&CONFIG_ACCOUNT_SEED], &jito_tip_payment::id());
        let tip_pdas = get_tip_pdas();

        let tip_receiver = Keypair::new();
        let config = Config {
            tip_receiver: tip_receiver.pubkey(),
            block_builder: jito_tip_distribution::id(),
            block_builder_commission_pct: 50,
            bumps: InitBumps {
                config: config_bump,
                tip_payment_account_0: tip_pdas[0].1,
                tip_payment_account_1: tip_pdas[1].1,
                tip_payment_account_2: tip_pdas[2].1,
                tip_payment_account_3: tip_pdas[3].1,
                tip_payment_account_4: tip_pdas[4].1,
                tip_payment_account_5: tip_pdas[5].1,
                tip_payment_account_6: tip_pdas[6].1,
                tip_payment_account_7: tip_pdas[7].1,
            },
        };
        let initial_accounts = get_initial_accounts(config);

        let (
            ProgramTestContext {
                banks_client,
                last_blockhash,
                payer,
                ..
            },
            new_tip_receiver,
        ) = get_test_with_tda(&initial_accounts).await;

        let program_before = banks_client
            .get_account_with_commitment(jito_tip_distribution::id(), CommitmentLevel::Processed)
            .await
            .unwrap()
            .unwrap();

        banks_client
            .process_transaction_with_commitment(
                Transaction::new_signed_with_payer(
                    &[
                        transfer(&payer.pubkey(), &tip_pdas[1].0, 1_000_000),
                        Instruction {
                            program_id: jito_tip_payment::id(),
                            data: jito_tip_payment::instruction::ChangeTipReceiver {}.data(),
                            accounts: jito_tip_payment::accounts::ChangeTipReceiver {
                                config: config_pubkey,
                                old_tip_receiver: tip_receiver.pubkey(),
                                new_tip_receiver,
                                block_builder: jito_tip_distribution::id(),
                                tip_payment_account_0: tip_pdas[0].0,
                                tip_payment_account_1: tip_pdas[1].0,
                                tip_payment_account_2: tip_pdas[2].0,
                                tip_payment_account_3: tip_pdas[3].0,
                                tip_payment_account_4: tip_pdas[4].0,
                                tip_payment_account_5: tip_pdas[5].0,
                                tip_payment_account_6: tip_pdas[6].0,
                                tip_payment_account_7: tip_pdas[7].0,
                                signer: payer.pubkey(),
                            }
                            .to_account_metas(None),
                        },
                    ],
                    Some(&payer.pubkey()),
                    &[&payer],
                    last_blockhash,
                ),
                CommitmentLevel::Processed,
            )
            .await
            .unwrap();

        let program_after = banks_client
            .get_account_with_commitment(jito_tip_distribution::id(), CommitmentLevel::Processed)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(program_after.lamports - program_before.lamports, 0);
    }

    #[tokio::test]
    async fn test_change_block_builder_pay_tip_receiver_program() {
        let (config_pubkey, config_bump) =
            Pubkey::find_program_address(&[&CONFIG_ACCOUNT_SEED], &jito_tip_payment::id());
        let tip_pdas = get_tip_pdas();

        let block_builder = Keypair::new();
        let config = Config {
            tip_receiver: jito_tip_distribution::id(),
            block_builder: block_builder.pubkey(),
            block_builder_commission_pct: 50,
            bumps: InitBumps {
                config: config_bump,
                tip_payment_account_0: tip_pdas[0].1,
                tip_payment_account_1: tip_pdas[1].1,
                tip_payment_account_2: tip_pdas[2].1,
                tip_payment_account_3: tip_pdas[3].1,
                tip_payment_account_4: tip_pdas[4].1,
                tip_payment_account_5: tip_pdas[5].1,
                tip_payment_account_6: tip_pdas[6].1,
                tip_payment_account_7: tip_pdas[7].1,
            },
        };
        let initial_accounts = get_initial_accounts(config);

        let ProgramTestContext {
            banks_client,
            last_blockhash,
            payer,
            ..
        } = get_test(&initial_accounts).await;

        let program_before = banks_client
            .get_account_with_commitment(jito_tip_distribution::id(), CommitmentLevel::Processed)
            .await
            .unwrap()
            .unwrap();

        banks_client
            .process_transaction_with_commitment(
                Transaction::new_signed_with_payer(
                    &[
                        transfer(&payer.pubkey(), &tip_pdas[1].0, 1_000_000),
                        Instruction {
                            program_id: jito_tip_payment::id(),
                            data: jito_tip_payment::instruction::ChangeBlockBuilder {
                                block_builder_commission: ALLOWED_BLOCK_BUILDERS[0].1,
                            }
                            .data(),
                            accounts: jito_tip_payment::accounts::ChangeBlockBuilder {
                                config: config_pubkey,
                                tip_receiver: jito_tip_distribution::id(),
                                old_block_builder: block_builder.pubkey(),
                                new_block_builder: ALLOWED_BLOCK_BUILDERS[0].0,
                                tip_payment_account_0: tip_pdas[0].0,
                                tip_payment_account_1: tip_pdas[1].0,
                                tip_payment_account_2: tip_pdas[2].0,
                                tip_payment_account_3: tip_pdas[3].0,
                                tip_payment_account_4: tip_pdas[4].0,
                                tip_payment_account_5: tip_pdas[5].0,
                                tip_payment_account_6: tip_pdas[6].0,
                                tip_payment_account_7: tip_pdas[7].0,
                                signer: payer.pubkey(),
                            }
                            .to_account_metas(None),
                        },
                    ],
                    Some(&payer.pubkey()),
                    &[&payer],
                    last_blockhash,
                ),
                CommitmentLevel::Processed,
            )
            .await
            .unwrap();

        let program_after = banks_client
            .get_account_with_commitment(jito_tip_distribution::id(), CommitmentLevel::Processed)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(program_after.lamports - program_before.lamports, 0);
    }

    #[tokio::test]
    async fn test_change_block_builder_pay_block_builder_program() {
        let (config_pubkey, config_bump) =
            Pubkey::find_program_address(&[&CONFIG_ACCOUNT_SEED], &jito_tip_payment::id());
        let tip_pdas = get_tip_pdas();

        let tip_receiver = Keypair::new();
        let config = Config {
            tip_receiver: tip_receiver.pubkey(),
            block_builder: jito_tip_distribution::id(),
            block_builder_commission_pct: 50,
            bumps: InitBumps {
                config: config_bump,
                tip_payment_account_0: tip_pdas[0].1,
                tip_payment_account_1: tip_pdas[1].1,
                tip_payment_account_2: tip_pdas[2].1,
                tip_payment_account_3: tip_pdas[3].1,
                tip_payment_account_4: tip_pdas[4].1,
                tip_payment_account_5: tip_pdas[5].1,
                tip_payment_account_6: tip_pdas[6].1,
                tip_payment_account_7: tip_pdas[7].1,
            },
        };
        let initial_accounts = get_initial_accounts(config);

        let ProgramTestContext {
            banks_client,
            last_blockhash,
            payer,
            ..
        } = get_test(&initial_accounts).await;

        let program_before = banks_client
            .get_account_with_commitment(jito_tip_distribution::id(), CommitmentLevel::Processed)
            .await
            .unwrap()
            .unwrap();

        banks_client
            .process_transaction_with_commitment(
                Transaction::new_signed_with_payer(
                    &[
                        transfer(&payer.pubkey(), &tip_pdas[1].0, 1_000_000),
                        Instruction {
                            program_id: jito_tip_payment::id(),
                            data: jito_tip_payment::instruction::ChangeBlockBuilder {
                                block_builder_commission: ALLOWED_BLOCK_BUILDERS[0].1,
                            }
                            .data(),
                            accounts: jito_tip_payment::accounts::ChangeBlockBuilder {
                                config: config_pubkey,
                                tip_receiver: tip_receiver.pubkey(),
                                old_block_builder: jito_tip_distribution::id(),
                                new_block_builder: ALLOWED_BLOCK_BUILDERS[0].0,
                                tip_payment_account_0: tip_pdas[0].0,
                                tip_payment_account_1: tip_pdas[1].0,
                                tip_payment_account_2: tip_pdas[2].0,
                                tip_payment_account_3: tip_pdas[3].0,
                                tip_payment_account_4: tip_pdas[4].0,
                                tip_payment_account_5: tip_pdas[5].0,
                                tip_payment_account_6: tip_pdas[6].0,
                                tip_payment_account_7: tip_pdas[7].0,
                                signer: payer.pubkey(),
                            }
                            .to_account_metas(None),
                        },
                    ],
                    Some(&payer.pubkey()),
                    &[&payer],
                    last_blockhash,
                ),
                CommitmentLevel::Processed,
            )
            .await
            .unwrap();

        let program_after = banks_client
            .get_account_with_commitment(jito_tip_distribution::id(), CommitmentLevel::Processed)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(program_after.lamports - program_before.lamports, 0);
    }

    #[test]
    fn test_tip_distribution_constants_match_tip_distribution_program() {
        assert_eq!(
            TIP_DISTRIBUTION_ACCOUNT_DISCRIMINATOR,
            TipDistributionAccount::DISCRIMINATOR
        );
        #[cfg(not(feature = "testnet"))]
        let expected = "4R3gSG8BpU4t19KYj8CfnbtRpnT8gtk4dvTHxVRwc2r7";
        #[cfg(feature = "testnet")]
        let expected = "DzvGET57TAgEDxvm3ERUM4GNcsAJdqjDLCne9sdfY4wf";
        assert_eq!(
            TIP_DISTRIBUTION_PROGRAM_ID,
            Pubkey::from_str_const(expected)
        );
    }

    async fn assert_change_tip_receiver_rejected(
        new_tip_receiver: Option<(Pubkey, Account)>,
        expected: InstructionError,
    ) {
        let (new_tip_receiver, initial_accounts) = match new_tip_receiver {
            Some((pubkey, account)) => (pubkey, vec![(pubkey, account)]),
            None => (Pubkey::new_unique(), vec![]),
        };
        let ProgramTestContext {
            mut banks_client,
            last_blockhash,
            payer,
            ..
        } = get_test(&initial_accounts).await;
        initialize_program(&mut banks_client, &payer, last_blockhash).await;

        let tx = Transaction::new_signed_with_payer(
            &[
                transfer(&payer.pubkey(), &get_tip_pdas()[1].0, 1_000_000_000),
                change_tip_receiver_ix(
                    payer.pubkey(),
                    new_tip_receiver,
                    payer.pubkey(),
                    payer.pubkey(),
                ),
            ],
            Some(&payer.pubkey()),
            &[&payer],
            last_blockhash,
        );
        let err = banks_client.process_transaction(tx).await.unwrap_err();
        assert_eq!(
            err.unwrap(),
            TransactionError::InstructionError(1, expected)
        );

        let config = banks_client
            .get_account(get_config_pda().0)
            .await
            .unwrap()
            .unwrap();
        let config = Config::try_deserialize(&mut config.data()).unwrap();
        assert_eq!(config.tip_receiver, payer.pubkey());
    }

    fn invalid_tip_receiver() -> InstructionError {
        InstructionError::Custom(ERROR_CODE_OFFSET + TipPaymentError::InvalidTipReceiver as u32)
    }

    #[tokio::test]
    async fn test_change_tip_receiver_to_attacker_wallet_fails() {
        // a funded system account, i.e. the caller's own wallet
        let wallet = Account {
            lamports: 1_000_000_000,
            data: vec![],
            owner: system_program::id(),
            executable: false,
            rent_epoch: u64::MAX,
        };
        assert_change_tip_receiver_rejected(
            Some((Pubkey::new_unique(), wallet)),
            invalid_tip_receiver(),
        )
        .await;
        // an account that doesn't exist yet
        assert_change_tip_receiver_rejected(None, invalid_tip_receiver()).await;
    }

    #[tokio::test]
    async fn test_change_tip_receiver_spoofed_tip_distribution_account_fails() {
        // valid tip distribution account data, but owned by some other program
        let (pubkey, mut account) = tip_distribution_account(0, false);
        account.owner = Pubkey::new_unique();
        assert_change_tip_receiver_rejected(Some((pubkey, account)), invalid_tip_receiver()).await;

        // owned by the tip distribution program, but not a TipDistributionAccount
        let (pubkey, mut account) = tip_distribution_account(0, false);
        account.data[..8].copy_from_slice(&jito_tip_distribution::state::Config::DISCRIMINATOR);
        assert_change_tip_receiver_rejected(Some((pubkey, account)), invalid_tip_receiver()).await;

        // too short to hold epoch_created_at
        let (pubkey, mut account) = tip_distribution_account(0, false);
        account.data.truncate(8 + 32 + 32 + 1 + 4);
        assert_change_tip_receiver_rejected(Some((pubkey, account)), invalid_tip_receiver()).await;

        // invalid Option tag for merkle_root
        let (pubkey, mut account) = tip_distribution_account(0, false);
        account.data[8 + 32 + 32] = 2;
        assert_change_tip_receiver_rejected(Some((pubkey, account)), invalid_tip_receiver()).await;
    }

    #[tokio::test]
    async fn test_change_tip_receiver_stale_tip_distribution_account_fails() {
        let mut context = get_test(&[]).await;
        context.warp_to_epoch(2).unwrap();
        let epoch = current_epoch(&mut context.banks_client).await;
        assert!(epoch > 0);

        for (epoch_created_at, merkle_root) in
            [(epoch - 1, false), (epoch - 1, true), (epoch + 1, false)]
        {
            let (stale_tda, account) = tip_distribution_account(epoch_created_at, merkle_root);
            context.set_account(&stale_tda, &account.into());

            let payer = context.payer.insecure_clone();
            let blockhash = context.get_new_latest_blockhash().await.unwrap();
            if context
                .banks_client
                .get_account(get_config_pda().0)
                .await
                .unwrap()
                .is_none()
            {
                initialize_program(&mut context.banks_client, &payer, blockhash).await;
            }

            let tx = Transaction::new_signed_with_payer(
                &[change_tip_receiver_ix(
                    payer.pubkey(),
                    stale_tda,
                    payer.pubkey(),
                    payer.pubkey(),
                )],
                Some(&payer.pubkey()),
                &[&payer],
                blockhash,
            );
            let err = context
                .banks_client
                .process_transaction(tx)
                .await
                .unwrap_err();
            assert_eq!(
                err.unwrap(),
                TransactionError::InstructionError(0, invalid_tip_receiver())
            );
        }
    }

    #[tokio::test]
    async fn test_change_tip_receiver_current_tip_distribution_account_ok() {
        for merkle_root in [false, true] {
            let mut context = get_test(&[]).await;
            let epoch = current_epoch(&mut context.banks_client).await;
            let (tda, account) = tip_distribution_account(epoch, merkle_root);
            let tda_lamports = account.lamports;
            context.set_account(&tda, &account.into());
            let ProgramTestContext {
                mut banks_client,
                last_blockhash,
                payer,
                ..
            } = context;
            initialize_program(&mut banks_client, &payer, last_blockhash).await;

            // point the receiver at the TDA, then pay accrued tips to it on the next change
            banks_client
                .process_transaction(Transaction::new_signed_with_payer(
                    &[change_tip_receiver_ix(
                        payer.pubkey(),
                        tda,
                        payer.pubkey(),
                        payer.pubkey(),
                    )],
                    Some(&payer.pubkey()),
                    &[&payer],
                    last_blockhash,
                ))
                .await
                .unwrap();
            let config = banks_client
                .get_account(get_config_pda().0)
                .await
                .unwrap()
                .unwrap();
            let config = Config::try_deserialize(&mut config.data()).unwrap();
            assert_eq!(config.tip_receiver, tda);

            banks_client
                .process_transaction(Transaction::new_signed_with_payer(
                    &[
                        transfer(&payer.pubkey(), &get_tip_pdas()[1].0, 1_000_000),
                        change_tip_receiver_ix(tda, tda, payer.pubkey(), payer.pubkey()),
                    ],
                    Some(&payer.pubkey()),
                    &[&payer],
                    last_blockhash,
                ))
                .await
                .unwrap();
            let tda_after = banks_client.get_account(tda).await.unwrap().unwrap();
            // block builder commission is 0 after initialize
            assert_eq!(tda_after.lamports - tda_lamports, 1_000_000);
        }
    }
}
