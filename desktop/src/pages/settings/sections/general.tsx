import { disable, enable, isEnabled } from '@tauri-apps/plugin-autostart'
import { openUrl } from '@tauri-apps/plugin-opener'
import { ExternalLink, Moon, Sun } from 'lucide-react'
import { useEffect, useState } from 'react'
import { toast } from 'sonner'
import { m } from '~/paraglide/messages.js'
import wechatQr from '~/assets/wechat-qr.jpg'
import { ReactComponent as GithubIcon } from '~/icons/github.svg'
import { ReactComponent as HeartIcon } from '~/icons/heart.svg'
import { ReactComponent as LinkIcon } from '~/icons/link.svg'
import * as config from '~/lib/config'
import { DisplayLanguageInput } from '~/components/display-language-input'
import { Button } from '~/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '~/components/ui/dialog'
import { Switch } from '~/components/ui/switch'
import { SettingsGroup, SettingsRow, type SettingsViewModel } from './shared'

/**
 * The OS owns this setting, not our config: the user can remove the login item from
 * system settings and a reinstall can clear it. So we read the real state on mount and
 * re-read it after every write instead of persisting a key that would drift.
 */
function LaunchAtStartupSwitch() {
	const [enabled, setEnabled] = useState(false)
	const [busy, setBusy] = useState(false)

	useEffect(() => {
		let cancelled = false
		isEnabled()
			.then((value) => {
				if (!cancelled) {
					setEnabled(value)
				}
			})
			.catch((error) => {
				console.error('failed to read autostart state', error)
			})
		return () => {
			cancelled = true
		}
	}, [])

	async function onCheckedChange(next: boolean) {
		setBusy(true)
		try {
			if (next) {
				await enable()
			} else {
				await disable()
			}
		} catch (error) {
			const message = next ? m.couldNotEnableLaunchAtStartup : m.couldNotDisableLaunchAtStartup
			toast.error(message({ error: String(error) }))
		}
		try {
			setEnabled(await isEnabled())
		} catch (error) {
			console.error('failed to read autostart state', error)
		}
		setBusy(false)
	}

	return <Switch checked={enabled} disabled={busy} onCheckedChange={onCheckedChange} />
}

export function GeneralSection({ vm }: { vm: SettingsViewModel }) {
	const [supportOpen, setSupportOpen] = useState(false)
	const themeLabels = { light: m.light, dark: m.dark } as const
	const themeIcons = { light: Sun, dark: Moon } as const

	return (
		<div className="space-y-5">
			<SettingsGroup>
				<SettingsRow label={m.displayLanguage()}>
					<DisplayLanguageInput value={vm.preference.displayLanguage} onSelect={vm.preference.setDisplayLanguage} className="w-52" />
				</SettingsRow>
				<SettingsRow label={m.theme()}>
					<div role="radiogroup" aria-label={m.theme()} className="inline-flex rounded-lg border border-border bg-muted/40 p-0.5">
						{config.themes.map((theme) => {
							const Icon = themeIcons[theme as keyof typeof themeIcons]
							const selected = vm.preference.theme === theme
							return (
								<button
									key={theme}
									type="button"
									role="radio"
									aria-checked={selected}
									aria-label={themeLabels[theme as keyof typeof themeLabels]()}
									title={themeLabels[theme as keyof typeof themeLabels]()}
									onClick={() => vm.preference.setTheme(theme as 'light' | 'dark')}
									className={`flex h-8 cursor-pointer items-center justify-center gap-1.5 rounded-md px-3 text-xs transition-colors ${
										selected ? 'bg-background text-foreground shadow-sm' : 'text-muted-foreground hover:text-foreground'
									}`}>
									{Icon && <Icon className="h-3.5 w-3.5" />}
									{themeLabels[theme as keyof typeof themeLabels]()}
								</button>
							)
						})}
					</div>
				</SettingsRow>
			</SettingsGroup>

			<SettingsGroup title={m.generalBehavior()}>
				<SettingsRow label={m.closeToTray()} description={m.generalTrayInfo()}>
					<Switch checked={vm.preference.closeToTray} onCheckedChange={vm.preference.setCloseToTray} />
				</SettingsRow>
				<SettingsRow label={m.launchAtStartup()} description={m.launchAtStartupInfo()}>
					<LaunchAtStartupSwitch />
				</SettingsRow>
				<SettingsRow label={m.preventSleep()} description={m.generalAwakeInfo()}>
					<Switch checked={vm.preference.preventSleep} onCheckedChange={vm.preference.setPreventSleep} />
				</SettingsRow>
				<SettingsRow label={m.portableUpdateDisabled()} description={m.portableUpdateDisabledInfo()}>
					<span className="rounded-md bg-muted px-2.5 py-1 text-xs text-muted-foreground">{m.off()}</span>
				</SettingsRow>
			</SettingsGroup>

			<section className="space-y-2">
				<h3 className="px-1 text-[13px] font-medium">{m.generalHelp()}</h3>
				<div className="grid grid-cols-2 gap-2">
					{[
						{ label: m.projectLink(), icon: LinkIcon, action: () => openUrl(config.aboutURL) },
						{ label: m.reportIssue(), icon: GithubIcon, action: vm.reportIssue },
						{ label: m.upstreamProject(), icon: ExternalLink, action: () => openUrl(config.upstreamRepoURL) },
						{ label: m.supportTheProject(), icon: HeartIcon, action: () => setSupportOpen(true), support: true },
					].map(({ label, icon: Icon, action, support }) => (
						<button
							key={label}
							type="button"
							onClick={action}
							className="flex min-h-11 items-center gap-2.5 rounded-lg border border-border/60 bg-card px-3 py-2.5 text-start text-xs font-medium transition-colors hover:bg-accent/45 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring">
							<Icon aria-hidden="true" className={`h-4 w-4 shrink-0 ${support ? 'fill-rose-500 text-rose-500' : 'text-muted-foreground'}`} />
							<span>{label}</span>
						</button>
					))}
				</div>
			</section>

			<Dialog open={supportOpen} onOpenChange={setSupportOpen}>
				<DialogContent className="max-w-md">
					<DialogHeader>
						<DialogTitle>{m.supportModalTitle()}</DialogTitle>
						<DialogDescription className="pt-1 text-xs leading-relaxed">{m.supportModalIntro()}</DialogDescription>
					</DialogHeader>
					<div className="flex flex-col items-center gap-3 py-1 text-center">
						<div className="rounded-xl border border-border/60 bg-white p-3 shadow-xs">
							<img src={wechatQr} alt={m.supportModalWechatTitle()} className="h-44 w-44 rounded-md object-contain" />
						</div>
						<div className="space-y-1">
							<p className="text-sm font-semibold">{m.supportModalWechatTitle()}</p>
							<p className="max-w-xs text-xs leading-relaxed text-muted-foreground">{m.supportModalWechatDesc()}</p>
						</div>
					</div>
					<div className="space-y-2.5 border-t border-border/60 pt-3">
						<p className="text-center text-[11px] leading-relaxed text-muted-foreground">{m.supportModalUpstreamNote()}</p>
						<div className="flex flex-wrap items-center justify-center gap-2">
							<Button type="button" size="sm" variant="outline" className="text-xs" onClick={() => openUrl(config.supportVibeURL)}>
								<HeartIcon aria-hidden="true" className="h-3.5 w-3.5 fill-rose-500 text-rose-500" />
								{m.supportUpstreamAuthor()}
							</Button>
							<Button type="button" size="sm" variant="ghost" className="text-xs" onClick={() => openUrl(config.repoURL)}>
								<GithubIcon aria-hidden="true" className="h-3.5 w-3.5" />
								{m.visitVibeCnRepo()}
							</Button>
						</div>
					</div>
				</DialogContent>
			</Dialog>
		</div>
	)
}
