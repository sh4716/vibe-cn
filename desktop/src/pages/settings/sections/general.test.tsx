// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { openUrl } from '@tauri-apps/plugin-opener'
import { TooltipProvider } from '~/components/ui/tooltip'
import * as config from '~/lib/config'
import { initialUpdateState } from '~/lib/updater'
import { m } from '~/paraglide/messages.js'
import { UpdaterContext } from '~/providers/updater'
import { GeneralSection } from './general'
import type { SettingsViewModel } from './shared'

vi.mock('@tauri-apps/plugin-autostart', () => ({ isEnabled: vi.fn(async () => false), enable: vi.fn(), disable: vi.fn() }))
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }))
vi.mock('sonner', () => ({ toast: { error: vi.fn() } }))

const vm = {
	preference: { displayLanguage: 'en-US', theme: 'light', closeToTray: false, preventSleep: false },
	reportIssue: vi.fn(),
} as unknown as SettingsViewModel

afterEach(() => {
	cleanup()
	vi.clearAllMocks()
})

function mount({ autoUpdate = true } = {}) {
	const value = {
		state: initialUpdateState,
		availableUpdate: false,
		updateApp: vi.fn(),
		checkNow: vi.fn(),
		installNow: vi.fn(),
		remindLater: vi.fn(),
		channel: 'stable' as const,
		setChannel: vi.fn(),
		autoUpdate,
		setAutoUpdate: vi.fn(),
		fakeUpdate: false,
		setFakeUpdate: vi.fn(),
	}
	render(
		<TooltipProvider>
			<UpdaterContext.Provider value={value}>
				<GeneralSection vm={vm} />
			</UpdaterContext.Provider>
		</TooltipProvider>,
	)
}

describe('update settings', () => {
	it('shows upstream auto-update as disabled in the Chinese Portable Edition', () => {
		mount({ autoUpdate: false })
		expect(screen.getByText(m.portableUpdateDisabled())).toBeTruthy()
		expect(screen.getByText(m.portableUpdateDisabledInfo())).toBeTruthy()
	})

	it('wires Help & Community links to Vibe-CN, upstream Vibe, and the WeChat support dialog', () => {
		mount()
		fireEvent.click(screen.getByRole('button', { name: m.projectLink() }))
		expect(openUrl).toHaveBeenCalledWith(config.aboutURL)

		fireEvent.click(screen.getByRole('button', { name: m.upstreamProject() }))
		expect(openUrl).toHaveBeenCalledWith(config.upstreamRepoURL)

		fireEvent.click(screen.getByRole('button', { name: m.supportTheProject() }))
		expect(screen.getByText(m.supportModalWechatTitle())).toBeTruthy()
		expect(screen.getByAltText(m.supportModalWechatTitle())).toBeTruthy()

		fireEvent.click(screen.getByRole('button', { name: m.supportUpstreamAuthor() }))
		expect(openUrl).toHaveBeenCalledWith(config.supportVibeURL)
	})
})
