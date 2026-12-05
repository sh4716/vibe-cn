import { describe, expect, it } from 'vitest'
import { getFriendlyModelName, isModelFile, withoutUnsupportedOptions, type ModelCapabilities } from './model'

const whisper: ModelCapabilities = {
	engine: 'whisper',
	requires_vad: false,
	languages: ['en'],
	language_detection: true,
	streaming: true,
	translation: true,
	timestamps: true,
	text_prompts: true,
}

const options = { lang: 'en', init_prompt: 'Punctuate. Use full sentences.', translate: true, n_threads: 4 }

describe('withoutUnsupportedOptions', () => {
	it('sends everything to a model that takes prompts and translation', () => {
		expect(withoutUnsupportedOptions(options, whisper)).toEqual(options)
	})

	it('drops the prompt and translation for engines that reject them, keeping the rest', () => {
		expect(withoutUnsupportedOptions(options, { ...whisper, engine: 'parakeet', text_prompts: false, translation: false })).toEqual({
			lang: 'en',
			n_threads: 4,
		})
	})

	it('leaves the options alone when no capabilities are known yet', () => {
		expect(withoutUnsupportedOptions(options, null)).toEqual(options)
		expect(withoutUnsupportedOptions(options, undefined)).toBe(options)
	})
})

describe('sherpa model extension support', () => {
	it('recognizes .sherpa manifests as valid transcription models with Chinese display names', () => {
		expect(isModelFile('firered-asr2-aed-zh.sherpa')).toBe(true)
		expect(isModelFile('sensevoice-small.sherpa')).toBe(true)
		expect(getFriendlyModelName('firered-asr2-aed-zh.sherpa')).toContain('FireRedASR2-AED')
		expect(getFriendlyModelName('sensevoice-small.sherpa')).toContain('SenseVoiceSmall')
	})
})
