// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/menu/catalog.rs
//! Static, closed catalog of commands exposed by `ramshared menu`.
//!
//! Every entry binds to a typed [`MenuAction`] variant with a unique,
//! non-reserved letter hotkey and explicit safety posture. No arbitrary shell
//! command strings exist anywhere in this table.

use crate::monitor::Language;

/// Navigation and control keys reserved in `Browse` mode; never used as item hotkeys.
#[cfg(test)]
const RESERVED_KEYS: &[char] = &['j', 'k', 'q', 'l', '/', 'r', 'y', 'n'];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MenuCategory {
    Observe,
    Diagnostics,
    Operations,
    Maintenance,
}

impl MenuCategory {
    pub(crate) fn label(self, lang: Language) -> &'static str {
        match (self, lang) {
            (Self::Observe, Language::En) => "Observe",
            (Self::Observe, Language::PtBr) => "Monitorar",
            (Self::Diagnostics, Language::En) => "Diagnose",
            (Self::Diagnostics, Language::PtBr) => "Diagnosticar",
            (Self::Operations, Language::En) => "Operate",
            (Self::Operations, Language::PtBr) => "Operar",
            (Self::Maintenance, Language::En) => "System",
            (Self::Maintenance, Language::PtBr) => "Sistema",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MenuSafety {
    ReadOnly,
    Interactive,
    MutatingConfirm,
}

impl MenuSafety {
    pub(crate) fn badge(self, lang: Language) -> &'static str {
        match (self, lang) {
            (Self::ReadOnly, Language::En) => "READ",
            (Self::ReadOnly, Language::PtBr) => "LEITURA",
            (Self::Interactive, _) => "TUI",
            (Self::MutatingConfirm, Language::En) => "CONFIRM",
            (Self::MutatingConfirm, Language::PtBr) => "CONFIRMAR",
        }
    }

    pub(crate) fn needs_pause(self) -> bool {
        !matches!(self, Self::Interactive)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MenuAction {
    Top,
    Status,
    MonitorCompact,
    Check,
    Doctor,
    ServiceStatus,
    RecoverStatus,
    ConfigShow,
    ConfigPlan,
    DownPlan,
    AutoUpdateStatus,
    BuildInfo,
    Help,
    StressDemo,
    Down,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct MenuItem {
    pub(crate) hotkey: char,
    pub(crate) action: MenuAction,
    pub(crate) category: MenuCategory,
    pub(crate) safety: MenuSafety,
    pub(crate) requires_root: bool,
    pub(crate) title_en: &'static str,
    pub(crate) title_pt: &'static str,
    pub(crate) summary_en: &'static str,
    pub(crate) summary_pt: &'static str,
    pub(crate) detail_en: &'static str,
    pub(crate) detail_pt: &'static str,
    pub(crate) when_en: &'static str,
    pub(crate) when_pt: &'static str,
    pub(crate) command_preview: &'static str,
}

impl MenuItem {
    pub(crate) fn title(&self, lang: Language) -> &'static str {
        match lang {
            Language::En => self.title_en,
            Language::PtBr => self.title_pt,
        }
    }

    pub(crate) fn summary(&self, lang: Language) -> &'static str {
        match lang {
            Language::En => self.summary_en,
            Language::PtBr => self.summary_pt,
        }
    }

    pub(crate) fn detail(&self, lang: Language) -> &'static str {
        match lang {
            Language::En => self.detail_en,
            Language::PtBr => self.detail_pt,
        }
    }

    pub(crate) fn when(&self, lang: Language) -> &'static str {
        match lang {
            Language::En => self.when_en,
            Language::PtBr => self.when_pt,
        }
    }
}

pub(crate) const MENU_ITEMS: &[MenuItem] = &[
    MenuItem {
        hotkey: 't',
        action: MenuAction::Top,
        category: MenuCategory::Observe,
        safety: MenuSafety::Interactive,
        requires_root: false,
        title_en: "Live Dashboard (top)",
        title_pt: "Painel ao Vivo (top)",
        summary_en: "Real-time RAM, ZRAM, GPU VRAM cache and SSD tiers",
        summary_pt: "RAM, ZRAM, cache GPU VRAM e SSD em tempo real",
        detail_en: "Opens the live RamShared telemetry TUI in the active language. Watch Tier 1 ZRAM compression, Tier 2 GPU VRAM cache residency, Tier 3 SSD spill and PSI stalls in real time. Keys inside: [p] pressure, [d] details, [?] glossary, [l] language, [q] return here.",
        detail_pt: "Abre o painel interativo de telemetria no idioma ativo. Acompanhe em tempo real a compressão ZRAM (Tier 1), o cache GPU VRAM (Tier 2), o transbordo SSD (Tier 3) e PSI. Teclas: [p] pressão, [d] detalhes, [?] glossário, [l] idioma, [q] voltar.",
        when_en: "Keep open during heavy workloads, installation, or stress runs to monitor live RAM/VRAM/SSD behavior.",
        when_pt: "Mantenha aberto durante cargas pesadas, instalação ou estresse para acompanhar RAM/VRAM/SSD ao vivo.",
        command_preview: "ramshared top",
    },
    MenuItem {
        hotkey: 's',
        action: MenuAction::Status,
        category: MenuCategory::Observe,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "Cascade Status",
        title_pt: "Status da Cascata",
        summary_en: "Health verdict, active tiers, daemon PID and swap table",
        summary_pt: "Veredito de saúde, tiers ativos, daemon e tabela swap",
        detail_en: "Prints a clean, human-readable health summary: overall verdict, protection phase, GPU VRAM cache state and headroom, all 3 active tiers (ZRAM, VRAM/origin, disk fallback), spill pump counters and the live kernel swap table. Read-only; makes zero changes.",
        detail_pt: "Exibe o resumo legível de saúde: veredito geral, fase de proteção, estado e headroom do cache GPU VRAM, os 3 tiers (ZRAM, VRAM/origin, disco fallback), bomba de spill e tabela de swap do kernel. Somente leitura; não altera o sistema.",
        when_en: "Run anytime for a quick one-screen health verification after boot, install, or upgrades.",
        when_pt: "Execute a qualquer momento para conferir a saúde geral após boot, instalação ou atualização.",
        command_preview: "ramshared status",
    },
    MenuItem {
        hotkey: 'm',
        action: MenuAction::MonitorCompact,
        category: MenuCategory::Observe,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "Compact Snapshot",
        title_pt: "Captura Compacta",
        summary_en: "Single one-shot telemetry frame without entering TUI",
        summary_pt: "Amostra única de telemetria sem abrir tela cheia",
        detail_en: "Samples one compact plain-text telemetry line with host RAM, swap usage, GPU cache residency and latency, then returns immediately. Ideal for quick spot-checks or pasting into an issue report.",
        detail_pt: "Coleta uma amostra compacta em texto simples com RAM do host, uso de swap, residência no cache GPU e latência, retornando na hora. Ideal para checagem rápida ou colar em diagnósticos.",
        when_en: "Use for instant single-line checks or sharing live telemetry in logs and bug reports.",
        when_pt: "Use para checagem instantânea em uma linha ou para colar telemetria em logs e diagnósticos.",
        command_preview: "ramshared monitor --compact --once",
    },
    MenuItem {
        hotkey: 'c',
        action: MenuAction::Check,
        category: MenuCategory::Diagnostics,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "Preflight Check",
        title_pt: "Verificação Preflight",
        summary_en: "Verify kernel modules, GPU CUDA/dxg, sysctl and budget",
        summary_pt: "Verifica módulos do kernel, GPU CUDA/dxg, sysctl e cota",
        detail_en: "Audits Linux/WSL2 readiness across SWAP, IO_URING, NBD, ZRAM, /dev/dxg, libcuda, nvidia-smi, VM sysctl parameters and published GPU VRAM admission headroom. Use before installation or after a kernel/driver update.",
        detail_pt: "Audita a prontidão do Linux/WSL2 em SWAP, IO_URING, NBD, ZRAM, /dev/dxg, libcuda, nvidia-smi, parâmetros sysctl de VM e headroom de admissão VRAM. Use antes de instalar ou após atualizar kernel/driver.",
        when_en: "Run before first-time install or after updating WSL2 kernel, NVIDIA drivers, or Windows.",
        when_pt: "Rode antes da primeira instalação ou após atualizar o kernel WSL2, driver NVIDIA ou Windows.",
        command_preview: "ramshared check",
    },
    MenuItem {
        hotkey: 'o',
        action: MenuAction::Doctor,
        category: MenuCategory::Diagnostics,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "System Doctor",
        title_pt: "Diagnóstico (doctor)",
        summary_en: "Preflight report plus actionable remediation guidance",
        summary_pt: "Relatório preflight com recomendações práticas",
        detail_en: "Runs the full preflight audit and appends prioritized, actionable next steps tailored to your detected Linux/WSL2 platform, GPU transport and active cascade posture. Read-only.",
        detail_pt: "Executa a auditoria preflight completa e adiciona próximos passos priorizados para a plataforma Linux/WSL2, transporte GPU e postura de cascata detectados. Somente leitura.",
        when_en: "Run when `status` or `check` shows a warning and you want exact remediation steps.",
        when_pt: "Rode quando `status` ou `check` indicar alerta e você quiser os passos exatos de correção.",
        command_preview: "ramshared doctor",
    },
    MenuItem {
        hotkey: 'v',
        action: MenuAction::ServiceStatus,
        category: MenuCategory::Diagnostics,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "Boot Service Policy",
        title_pt: "Política de Boot",
        summary_en: "Inspect systemd boot-policy state for cascade units",
        summary_pt: "Mostra o estado de ativação no boot das units systemd",
        detail_en: "Queries whether ramshared-cascade, ramshared-supervisor and ramshared-host-gate are enabled to start automatically at boot. Pure read-only check; never starts, stops or edits units.",
        detail_pt: "Consulta se ramshared-cascade, ramshared-supervisor e ramshared-host-gate iniciam automaticamente no boot. Verificação somente leitura; nunca inicia, para ou edita units.",
        when_en: "Confirm whether the 3-tier cascade is enrolled to start automatically on WSL2/Linux boot.",
        when_pt: "Confirme se a cascata de 3 tiers está configurada para subir automaticamente no boot.",
        command_preview: "ramshared service status",
    },
    MenuItem {
        hotkey: 'e',
        action: MenuAction::RecoverStatus,
        category: MenuCategory::Diagnostics,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "Recovery Ledger",
        title_pt: "Estado de Recuperação",
        summary_en: "Check paused workloads and recovery ledger state",
        summary_pt: "Consulta workloads pausados e registro de recuperação",
        detail_en: "Reads the workload supervisor recovery ledger to report whether any managed process group was paused under severe pressure or is awaiting operator resume. Read-only.",
        detail_pt: "Lê o registro do supervisor de workloads para informar se algum processo gerenciado foi pausado sob pressão severa ou aguarda retomada pelo operador. Somente leitura.",
        when_en: "Inspect after a severe memory-pressure event to see if the supervisor paused any workload.",
        when_pt: "Consulte após um pico severo de memória para ver se o supervisor pausou algum workload.",
        command_preview: "ramshared recover --status",
    },
    MenuItem {
        hotkey: 'g',
        action: MenuAction::ConfigShow,
        category: MenuCategory::Operations,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "Show Resource Config",
        title_pt: "Ver Configuração",
        summary_en: "Display active RAM, ZRAM and VRAM resource profile",
        summary_pt: "Exibe o perfil ativo de recursos RAM, ZRAM e VRAM",
        detail_en: "Displays the active RamShared resource configuration profile, configured ZRAM and VRAM lease limits, safety cushions and detected hardware sizing boundaries. Read-only.",
        detail_pt: "Exibe o perfil ativo de configuração do RamShared, limites configurados de ZRAM e cota VRAM, margens de segurança e fronteiras de hardware detectadas. Somente leitura.",
        when_en: "Review active ZRAM size, VRAM safety floor, and discovered SSD origin paths.",
        when_pt: "Revise o tamanho ativo do ZRAM, a reserva de VRAM e os discos SSD de origem descobertos.",
        command_preview: "ramshared config show",
    },
    MenuItem {
        hotkey: 'f',
        action: MenuAction::ConfigPlan,
        category: MenuCategory::Operations,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "Resource Config Plan",
        title_pt: "Plano de Configuração",
        summary_en: "Dry-run resource sizing plan without applying changes",
        summary_pt: "Simula o plano de dimensionamento sem aplicar mudanças",
        detail_en: "Computes a dry-run hardware sizing recommendation for ZRAM capacity, GPU VRAM cache lease and safety headroom based on current host memory and GPU inventory. Writes nothing to disk.",
        detail_pt: "Calcula uma simulação de dimensionamento recomendado para capacidade ZRAM, cota de cache GPU VRAM e margem de segurança conforme a RAM e GPU atuais. Não grava arquivos.",
        when_en: "Preview recommended tier sizes before changing RAM allocation, GPU hardware, or SSD sink.",
        when_pt: "Simule tamanhos recomendados antes de mudar RAM do WSL2, GPU ou disco SSD de origem.",
        command_preview: "ramshared config plan",
    },
    MenuItem {
        hotkey: 'p',
        action: MenuAction::DownPlan,
        category: MenuCategory::Operations,
        safety: MenuSafety::ReadOnly,
        requires_root: true,
        title_en: "Teardown Plan (down --plan)",
        title_pt: "Plano de Desligamento",
        summary_en: "Read-only swapoff headroom check before stopping tiers",
        summary_pt: "Verifica headroom de swapoff antes de parar os tiers",
        detail_en: "Computes exact available RAM, safety reserve, margin and any deficit to prove whether `ramshared down` can drain swap cleanly without risking OOM or hang. Requires root to inspect the lifecycle binding.",
        detail_pt: "Calcula RAM disponível, reserva de segurança, margem e eventual déficit para provar se `ramshared down` consegue drenar o swap sem risco de OOM ou travamento. Requer root para ler o binding.",
        when_en: "Always check before running [x] Ordered Teardown on a busy host with active swap pages.",
        when_pt: "Sempre confira antes de executar [x] Desligamento Seguro com páginas ativas em swap.",
        command_preview: "ramshared down --plan",
    },
    MenuItem {
        hotkey: 'b',
        action: MenuAction::StressDemo,
        category: MenuCategory::Operations,
        safety: MenuSafety::MutatingConfirm,
        requires_root: false,
        title_en: "Bounded Stress Demo",
        title_pt: "Teste de Estresse Seguro",
        summary_en: "Short bounded memory ramp (20%->35%, 512 MiB floor)",
        summary_pt: "Rampa curta e limitada de memória (20%->35%, piso 512 MiB)",
        detail_en: "Runs a short, bounded memory allocation ramp (20% to 35% in 5% steps, 5s hold, 3s drain) with a strict 512 MiB free-RAM safety floor to exercise compression and telemetry safely. Requires [y] confirmation.",
        detail_pt: "Executa uma rampa curta e limitada de memória (20% a 35% em passos de 5%, 5s de retenção, 3s de drenagem) com piso estrito de 512 MiB de RAM livre para testar a cascata com segurança. Exige confirmação [y].",
        when_en: "Validate live ZRAM compression, GPU VRAM cache hits, and zero-corruption SHA-256 readback.",
        when_pt: "Valide ao vivo a compressão ZRAM, acertos no cache VRAM e leitura bit-exata com SHA-256.",
        command_preview: "ramshared stress --start 20 --target 35 --step 5 --hold-sec 5 --drain-sec 3 --min-ram-mb 512",
    },
    MenuItem {
        hotkey: 'x',
        action: MenuAction::Down,
        category: MenuCategory::Operations,
        safety: MenuSafety::MutatingConfirm,
        requires_root: true,
        title_en: "Ordered Teardown (down)",
        title_pt: "Desligamento Seguro (down)",
        summary_en: "Swapoff-first ordered stop of all managed cascade tiers",
        summary_pt: "Parada ordenada swapoff-first de todos os tiers gerenciados",
        detail_en: "Performs safe swapoff-first drain of all managed swap devices before stopping ramsharedd to prevent ghost swap hangs. Always inspect [p] Teardown Plan first. Requires root and [y] confirmation.",
        detail_pt: "Executa a drenagem segura swapoff-first de todos os dispositivos gerenciados antes de encerrar o ramsharedd, evitando travamento por ghost swap. Consulte [p] Plano de Desligamento antes. Requer root e [y].",
        when_en: "Stop the cascade cleanly before maintenance, manual uninstall, or SSD reconfiguration.",
        when_pt: "Pare a cascata com segurança antes de manutenção, desinstalação ou troca do disco SSD.",
        command_preview: "ramshared down",
    },
    MenuItem {
        hotkey: 'u',
        action: MenuAction::AutoUpdateStatus,
        category: MenuCategory::Maintenance,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "Auto-Update Status",
        title_pt: "Status de Auto-Update",
        summary_en: "Show signed bundle updater policy and active release",
        summary_pt: "Mostra política do atualizador assinado e versão ativa",
        detail_en: "Reports the installed release identity, OpenPGP-signed bundle updater timer posture and any pending staged update state without downloading packages or restarting services.",
        detail_pt: "Mostra a versão instalada, a postura do timer do atualizador de pacotes assinados com OpenPGP e eventual atualização pendente, sem baixar pacotes nem reiniciar serviços.",
        when_en: "Verify OpenPGP release signing policy and check whether a newer signed release is staged.",
        when_pt: "Verifique a política OpenPGP e confira se há um novo pacote assinado aguardando instalação.",
        command_preview: "ramshared install --auto-update --status",
    },
    MenuItem {
        hotkey: 'i',
        action: MenuAction::BuildInfo,
        category: MenuCategory::Maintenance,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "Version & Build Info",
        title_pt: "Versão e Build",
        summary_en: "Print binary version, git commit and provenance metadata",
        summary_pt: "Imprime versão do binário, commit git e procedência",
        detail_en: "Prints exact semantic release version, target triple, git commit and build provenance metadata. Use to verify BINARY_MATCH between installed CLI and running daemon.",
        detail_pt: "Exibe a versão semântica exata, arquitetura alvo, commit git e procedência de compilação. Use para auditar BINARY_MATCH entre o binário instalado e o daemon ativo.",
        when_en: "Audit exact installed version, commit hash, and binary provenance after an upgrade.",
        when_pt: "Audite a versão exata instalada, commit git e procedência do binário após atualizar.",
        command_preview: "ramshared --build-info",
    },
    MenuItem {
        hotkey: 'h',
        action: MenuAction::Help,
        category: MenuCategory::Maintenance,
        safety: MenuSafety::ReadOnly,
        requires_root: false,
        title_en: "Full CLI Reference",
        title_pt: "Referência CLI Completa",
        summary_en: "Print the static `ramshared --help` synopsis",
        summary_pt: "Exibe a sintaxe estática de `ramshared --help`",
        detail_en: "Prints the complete, parser-verified reference of all RamShared subcommands, flags and lifecycle workflows for scripting, systemd units and non-interactive automation.",
        detail_pt: "Exibe a referência completa e verificada de todos os subcomandos, flags e fluxos do RamShared para scripts, units systemd e automação não interativa.",
        when_en: "Look up exact CLI flags for shell scripts, CI pipelines, or systemd unit files.",
        when_pt: "Consulte flags exatas da CLI para scripts shell, pipelines CI ou arquivos systemd.",
        command_preview: "ramshared --help",
    },
];

pub(crate) fn filter_indices(query: &str) -> Vec<usize> {
    let needle = query.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return (0..MENU_ITEMS.len()).collect();
    }
    MENU_ITEMS
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            item.hotkey.to_string() == needle
                || item.title_en.to_ascii_lowercase().contains(&needle)
                || item.title_pt.to_ascii_lowercase().contains(&needle)
                || item.summary_en.to_ascii_lowercase().contains(&needle)
                || item.summary_pt.to_ascii_lowercase().contains(&needle)
                || item.command_preview.to_ascii_lowercase().contains(&needle)
                || item
                    .category
                    .label(Language::En)
                    .to_ascii_lowercase()
                    .contains(&needle)
                || item
                    .category
                    .label(Language::PtBr)
                    .to_ascii_lowercase()
                    .contains(&needle)
        })
        .map(|(index, _)| index)
        .collect()
}

pub(crate) fn find_by_hotkey(hotkey: char) -> Option<usize> {
    let key = hotkey.to_ascii_lowercase();
    MENU_ITEMS.iter().position(|item| item.hotkey == key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn catalog_hotkeys_are_unique_and_non_reserved() {
        let mut seen = HashSet::new();
        for item in MENU_ITEMS {
            assert!(
                item.hotkey.is_ascii_lowercase(),
                "hotkey {} must be lowercase ASCII",
                item.hotkey
            );
            assert!(
                !RESERVED_KEYS.contains(&item.hotkey),
                "hotkey {} collides with RESERVED_KEYS",
                item.hotkey
            );
            assert!(
                seen.insert(item.hotkey),
                "duplicate menu hotkey: {}",
                item.hotkey
            );
            assert!(!item.title(Language::En).is_empty());
            assert!(!item.title(Language::PtBr).is_empty());
            assert!(!item.summary(Language::En).is_empty());
            assert!(!item.summary(Language::PtBr).is_empty());
            assert!(!item.detail(Language::En).is_empty());
            assert!(!item.detail(Language::PtBr).is_empty());
            assert!(!item.when(Language::En).is_empty());
            assert!(!item.when(Language::PtBr).is_empty());
            assert!(!item.safety.badge(Language::En).is_empty());
            assert!(!item.safety.badge(Language::PtBr).is_empty());
        }
        assert_eq!(find_by_hotkey('T'), Some(0));
        assert_eq!(find_by_hotkey('z'), None);
        assert!(!MenuSafety::Interactive.needs_pause());
        assert!(MenuSafety::ReadOnly.needs_pause());
        assert!(MenuSafety::MutatingConfirm.needs_pause());
    }

    #[test]
    fn catalog_filter_matches_en_pt_and_command_preview_safely() {
        assert_eq!(filter_indices("").len(), MENU_ITEMS.len());
        let pt_matches = filter_indices("desligamento");
        assert!(pt_matches.iter().any(|&i| MENU_ITEMS[i].hotkey == 'p'));
        assert!(pt_matches.iter().any(|&i| MENU_ITEMS[i].hotkey == 'x'));

        let cmd_matches = filter_indices("--auto-update");
        assert_eq!(cmd_matches.len(), 1);
        assert_eq!(MENU_ITEMS[cmd_matches[0]].hotkey, 'u');

        assert!(filter_indices("definitely-no-such-command-xyz").is_empty());
    }
}
