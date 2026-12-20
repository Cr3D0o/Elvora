import ElvoraCore
import Foundation

/// The launcher's language: English, read from l10n/en.json. Elvora ships no other language
/// files and offers no language picker.
struct Language {
    /// "en": the only code the launcher has.
    let code: String

    private init(code: String) { self.code = code }

    static let english = Language(code: LanguageFiles.english)

    var rawValue: String { code }

    /// The console language a game starts in when its own setting follows the launcher.
    var consoleLanguage: Int { 1 }

    /// The locale dates, numbers and capitals follow.
    var locale: Locale { Locale(identifier: "en_US") }
}

/// Every user-facing text, read from l10n/en.json. A text it does not have is the key itself.
enum T {
    /// English, fixed: there is no language selection.
    static let language = Language.english

    /// The built-in file: Contents/Resources/l10n in the app (scripts/bundle.sh copies it), else
    /// the source tree's for `swift run` and the previews.
    static var builtInFolder: URL {
        if let bundled = Bundle.main.resourceURL?.appendingPathComponent("l10n"),
           FileManager.default.fileExists(atPath: bundled.appendingPathComponent("en.json").path) { return bundled }
        return sourceFolder
    }

    static let sourceFolder = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent("../../l10n").standardized

    nonisolated(unsafe) static var texts = load()

    static func load(_ folders: [URL] = [builtInFolder]) -> LanguageTexts {
        LanguageTexts(LanguageFiles.load(folders) { NSLog("[elvora-launcher] %@", $0) })
    }

    static var locale: Locale { language.locale }

    /// The text of the JSON key [key] in English.
    static func string(_ key: String) -> String { texts.text(key, in: language.code) }

    static func text(_ key: Key) -> String { string(key.rawValue) }

    static func format(_ key: Key, _ arguments: CVarArg...) -> String {
        String(format: text(key), arguments: arguments)
    }

    /// Every JSON key the code reads, from each texts enum (`T.Key`, `TPrep.Key`, …): the check
    /// in Tests/ElvoraTests has en.json hold them all, and nothing else.
    static var codeKeys: [String] {
        [
            T.Key.allCases.map(\.rawValue),
            TAddons.Key.allCases.map(\.rawValue),
            TFiles.Key.allCases.map(\.rawValue),
            TK.Key.allCases.map(\.rawValue),
            TA.Key.allCases.map(\.rawValue),
            TB.Key.allCases.map(\.rawValue),
            TW.Key.allCases.map(\.rawValue),
            TCap.Key.allCases.map(\.rawValue),
            TChat.Key.allCases.map(\.rawValue),
            TCloud.Key.allCases.map(\.rawValue),
            TP.Key.allCases.map(\.rawValue),
            FP.Key.allCases.map(\.rawValue),
            TE.Key.allCases.map(\.rawValue),
            FS.Key.allCases.map(\.rawValue),
            TU.Key.allCases.map(\.rawValue),
            TF.Key.allCases.map(\.rawValue),
            TPresets.Key.allCases.map(\.rawValue),
            TG.Key.allCases.map(\.rawValue),
            TH.Key.allCases.map(\.rawValue),
            JS.Key.allCases.map(\.rawValue),
            TL.Key.allCases.map(\.rawValue),
            PT.Key.allCases.map(\.rawValue),
            TPow.Key.allCases.map(\.rawValue),
            TPrep.Key.allCases.map(\.rawValue),
            TVX.Key.allCases.map(\.rawValue),
            TUnlock.Key.allCases.map(\.rawValue),
            TPro.Key.allCases.map(\.rawValue),
            TC.Key.allCases.map(\.rawValue),
            SP.Key.allCases.map(\.rawValue),
            TS.Key.allCases.map(\.rawValue),
            TChal.Key.allCases.map(\.rawValue),
            TSteam.Key.allCases.map(\.rawValue),
        ].flatMap { $0 }
    }

    enum Key: String, CaseIterable {
        case togetherErrorBadRequest, togetherErrorSignedOut, togetherErrorForbidden, togetherErrorNotFound, togetherErrorConflict, togetherErrorFull, togetherErrorTooLarge, togetherErrorInternal, togetherErrorOther
        case welcome, chooseTheme, chooseThemeSubtitle, chooseFolder, chooseFolderSubtitle
        case pickFolder, changeFolder, gamesFound, noGamesFound, continueAction, back, start, skip
        case games, library, settings, settingsSearch, settingsSearchNone, play, playArcane, unlock, unlocking, cancel, queued, update, retry, options
        case locked, ready, updateAvailable, failed, starting, startingText, running
        case stepUnwrap, stepRelink, stepCopy, stepBundle, stepFinish
        case titleID, version, size, status, folder
        case gameSettings, resolution, resolutionDefault, display, windowed, fullscreen, windowSize, vsync, on, off, onboardingStep
        case displayDefaults, displayDefaultsDetail, displayBorderless, followDefault, useDisplayDefaults, useDisplayDefaultsDetail, startAnimation, startAnimationDetail
        case overlay, overlayDetail, overlayOff, overlayTopLeft, overlayTopRight, overlayBottomLeft, overlayBottomRight, overlayStyle, overlayMinimal, overlayDetailed, frameGeneration, frameGenerationDetail, frameGenerationLowPower, upscaling, upscalingDetail, upscalingBilinear, upscalingFsr1, fsrSharpness, fsrSharpnessDetail, linkNoGame, folderNoGames, useGamesFolder, useGamesFolderDetail, useGamesFolderConfirm, addFolder, addFolderDetail, removeFolder, removeFolderAsk, folderRemoved, folderNotConnected, folderGames, folderOneGame, copyLink, linkCopied, saveSync, saveSyncDetail, saveSyncNoFolder, syncFolder, syncFolderICloud, syncFolderNone, savesSyncedFrom, saveSyncFailed, clips, clipsDetail, clipLength, seconds, clipsNeedPermission, clipsNeedPermissionDetail, clipsOff, clipsOffDetail, clipSaved = "clipSavedTitle", clipSavedDetail, clipFailed, lowPowerTitle, lowPowerFrameGeneration, lowPowerRefresh, gameLanguage, followLauncher
        case newGame, newGames, newGameDetail
        case reinstall, showInFinder, openLog, uninstall, clearShaderCache, uninstallConfirm, uninstallDone, uninstallKeeps, uninstallFailed, cacheCleared
        case deleteGame, deleteGameDetail, deleteGameTitle, deleteGameGoes, deleteGameGoesForever, deleteGameWith, deleteGameStays, deleteGameDone, deleteGameDoneForever
        case deleteGameFailed, deleteGameForeverTitle, deleteGameNoTrash, deleteGameForever, deleteGameRefusedFolder, deleteGameRefusedLink, deleteGameRefusedShared, deleteGamePartly
        case trashMac, gameBusyUpdating
        case appearance, theme, accent, background, backgroundTheme, backgroundImage, backgroundVideo, chooseFile, gameArtwork
        case motion, motionFull, motionReduced, sounds, launcherVolume, launcherVolumeDetail, storage, rescan, about, aboutText, toolkitVersion
        case profileName, behaviour, hideWhilePlaying, rosettaMissing, rosettaInstall
        case settingsGroupOnline, settingsGroupPlay, settingsGroupSystem, settingsSectionSound, settingsSectionWhilePlaying, settingsSectionRecording, settingsSectionSocial, settingsSectionWindow, settingsSectionSync
        case moveToApplications, moveToApplicationsText, moveNow, later, noToolkit
        case emptyLibraryTitle, emptyLibraryText, scanning, allGames, sortName, playTime
        case themeCosmic, themeAurora, themeSunset, themeGlass, themeObsidian, themeNeonTokyo, themeDeepOcean, themeEmber, themePhantom, themeTactical, themeNordic, themeWhiteout, themeSynthwave, themeCarbon, themeCrimson, themeArctic
        case themeCosmicDetail, themeAuroraDetail, themeSunsetDetail, themeGlassDetail, themeObsidianDetail, themeNeonTokyoDetail, themeDeepOceanDetail, themeEmberDetail, themePhantomDetail, themeTacticalDetail, themeNordicDetail, themeWhiteoutDetail, themeSynthwaveDetail, themeCarbonDetail, themeCrimsonDetail, themeArcticDetail
        case hintMove, hintGame, hintSelect, hintBack, hintOptions
        case unlockFailed, startFailed, gameEnded, logTitle, close, quit, confirm
        case unlockLeftOutEncrypted, unlockLeftOutNotRelinked
        case unreadableDump
        case xboxTitle, xboxNotSupported, xboxCheckArcane, xboxCheckArcaneDetail, xboxArcaneChecking, xboxArcaneCancel, xboxArcaneCancelled, xboxArcaneBlocked, xboxArcaneReady, xboxArcaneFailed, xboxArcaneStages, xboxArcaneRecheck, xboxArcaneRecheckDetail
        case xboxPlayNative, xboxPlayNativeDetail, xboxPlayNativeStarting, xboxPlayNativeRunning, xboxPlayNativeStopping, xboxPlayNativeStopped, xboxPlayNativeStop, xboxPlayNativeStopDetail, xboxPlayNativeAlreadyRunning, xboxNativeSessionEnded, xboxNativePreflightSkipped
        case xboxPlayVX, xboxPlayVXDetail, xboxPlayStarting, xboxPlayRunning, xboxPlayStop, xboxPlayStopDetail, xboxPlayStopping, xboxPlayStopped, xboxPlayFailed, xboxPlayReadiness, xboxPlayReadinessReady, xboxPlayOpenLog
        case xboxVXNoExecutable, xboxVXDiagnosticRunning, xboxVXAlreadyRunning, xboxVXStillStopping, xboxVXStopFirst, xboxVXPreflightSkipped, xboxVXTitleExited, xboxVXGPUFailed, xboxVXGPUStopped, xboxRuntimePanel, xboxRuntimePanelDetail
        case togetherIntro, togetherIntroDetail, togetherEmail, togetherSendCode, togetherWithWebsite, togetherWithWebsiteDetail, togetherCodeSent, togetherCode, togetherSignIn, togetherOtherEmail, togetherTypeCode, togetherOpenWebsite, togetherWelcome, togetherSignOut, togetherOnline, togetherConnected, togetherConnecting, togetherSignedOutElsewhere, togetherEmailInvalid, togetherCodeWrong, togetherCodeExpired, togetherCodeLocked, togetherTooMany, togetherUnreachable
        case togetherWithPhone, togetherWithPhoneDetail, togetherOnPhone, togetherPhoneDeclined, togetherPhoneSignedIn
        case profileTitle, profileMine, profileMineDetail, profileGames, profileHours, profileTrophies, profilePoints, profileGamesTitle, profileRecentTrophies, profilePrivate, profileFriendsOnly, profileDetailsPrivate, profileFailed, profileNoGames, profileNoTrophies, profileLoading, profileHoursMinutes, profileHoursOnly, profileMinutes, profileLastPlayed, profileYou, profileFriend
        case rarityCommon, rarityUncommon, rarityRare, rarityVeryRare, rarityUltraRare
        case togetherEditProfile, togetherName, togetherBio, togetherCountry, togetherCountryChoose, togetherCountryNone, togetherCountrySearch, togetherCountryNoMatch, togetherSaveProfile, togetherProfileSaved, togetherHandle, togetherHandleDetail, togetherHandleAgain, togetherChangeHandle, togetherHandleChanged, togetherHandleTaken, togetherHandleReserved, togetherHandleInvalid, togetherNoLinks, togetherPrivacyTitle, privacyLibrary, privacyTrophies, privacyFriends, privacyPresence, privacySearch, visibilityEveryone, visibilityFriends, visibilityNobody, visibilityNoOne
        case messagesTitle, messagesNone, messagesStart, messagesSayHello, messagesYou, messagesDeleted, messagesWrite, messagesFrom, messagesPick, messagesEmptyThread, messagesFailed, messagesEdited, messagesSend, quickHello, quickOnMyWay, quickJoinMe, quickOneSec
        case partyTitle, partyStart, partyStartDetail, partyOpen, partyOpenDetail, partyJoinOf, partySize, partyDecline, partyNone, partyMembers, partyLeader, partyInVoice, partyInviteFriends, partyInvite, partyInvited, partyLeave, partyInvites, partyJoined, partyLeft, partyKicked, partyEnded, partyFull, friendsInParty
        case togetherServer, togetherServerDetail, togetherServerForced, togetherServerUse, togetherServerInvalid, togetherServerNow
        case gameJoinable, gameJoin, gameDecline, gameInviteTitle, gamePlayers, gamePlayersOne, gameInvited, gameNotHere, gameUnlockFirst, gameSessionFull, gameCloseFirst, sessionEnded, gameJoined, togetherFriendsJoin, togetherFriendsJoinDetail
        case voiceJoin, voiceJoinDetail, voiceInCall, voiceMic, voicePushToTalk, voicePushToTalkOn, voicePushToTalkOff, voiceTalkKey, voiceTalkKeyDetail, voiceTalkKeySet, voiceLeave, voiceNoMic, voiceJoined
        case voiceMovedPhone, voiceMovedAway, voiceTakeBack, voiceOnPhone, voiceOnOtherDevice
        case togetherLinkBlocked
        case togetherOnlinePlay, togetherOnlinePlayDetail, togetherOnlineLog, togetherOnlineLogDetail
        case messagesTyping, messagesTypingMany
        case callRinging, callAnswer, callDecline, callKeys, callWith, callCalling, callFriend, callHangUp, callMissed, callDeclined, callEnded, callNoAnswer, callAnsweredElsewhere, voiceMuted, voiceSpeaking
        case messagesNewGroup, messagesNewGroupDetail, messagesGroupName, messagesGroupPicked, messagesGroupCreate, messagesGroupPick, messagesGroupMade
        case partyMakeLeader, partyRemove = "partyKick", partyNowLeads, partyRemoved, partyYouLead
        case friendsTitle, friendsSignIn, friendsAccept, friendsDecline, friendsWantsToBe, friendsAddByHandle, friendsSendRequest, friendsNone, friendsYourHandle, friendsWaiting, friendsOffline, friendsOnline, friendsAway, friendsPlaying, friendsPlayingFor, friendsRequestSent, friendsCancelRequest, friendsRequestCancelled, friendsNowFriends, friendsNoOne, friendsAsked, friendsOnlineCount, friendsRemove, friendsRemoved, askRemoveFriend
        case remotePlayNeedsPermission, remotePlayPermissionTitle, themes, themesDetail, themeStudio, themeStudioDetail, themeStudioSubtitle, themesOnMac, themesHub, hubLoading, hubFailed, hubEmpty, installThemeFile, themeBy, themeActive, themeInstalled, themeDownloading, themeInstallFailed, themeSaveFailed, themeSaved, themeName, themeAuthor, themeMotion, themeHue, themeHighlight, themeDepth, themeAccent, themeBackground, themeNoFile, themeRemoveBackground, themeMusic, themeMusicDetail, menuMusicDetail, themeRemoveMusic, exportTheme, exportThemeDetail, shareTheme, shareThemeDetail, shareThemeHint, themeShareNext, deleteTheme, newThemeName
        case themeGallerySubtitle, themeGalleryBuiltIn, themeGalleryCustom, themeGalleryPreview, themeGalleryApply, themeGalleryCancel, themeGallerySelected, themeGalleryDescription, themeGalleryPalette, themeGalleryQuickPreset, themeGalleryPerformance, themeGalleryRestore, themeGalleryCustomize, themeGalleryDuplicate, themeGalleryImport, themeGalleryExport, themeGalleryReset, themeGalleryNoCustom, themeGalleryHub, themeGalleryHubPreview
        case studioColors, studioBackground, studioEffects, studioSurfaces, studioLayout, studioMotion, studioTypography, studioAdvanced, studioSecondaryAccent, studioSurfaceColor, studioCardColor, studioBorderColor, studioTextColor, studioMutedColor, studioGlowColor, studioSelectionColor, studioBackgroundType, studioBrightness, studioSaturation, studioBlur, studioVignette, studioAnimationSpeed, studioIntensity, studioGradientAngle, studioParticles, studioEffectPreset, studioGlow, studioShadow, studioBorderStrength, studioSurfaceStyle, studioCornerRadius, studioPanelOpacity, studioCardOpacity, studioBorderWidth, studioBorderOpacity, studioDensity, studioTileSize, studioSpacing, studioHeroSize, studioShowMetadata, studioShowTitles, studioMotionPreset, studioMotionIntensity, studioTransitions, studioTextScale, studioTitleScale, studioMetadataScale, studioFont, studioFontWeight, studioContrast, studioResetAll, studioPreset, studioMyPresets, studioSavePreset
        case controls, controlsHint, controlsFromGame, pressKey, resetControls, noKey, dpad, leftStick, rightStick, touchpadLeft, touchpadRight
        case directionUp, directionDown, directionLeft, directionRight, keySpace, keyEnter
        case mouseLeft, mouseRight, mouseMiddle, mouseBack, mouseForward, wheelUp, wheelDown
        case trophies, trophyHidden, trophyHiddenDetail, trophyShow, trophyHide, alwaysShowHiddenTrophies = "showHiddenTrophies", alwaysShowHiddenTrophiesDetail, trophyLocked, gradePlatinum, gradeGold, gradeSilver, gradeBronze
        case phoneServer, phoneServerDetail = "phoneServerDetailMac", phoneAddress, phonePairingTitle, phonePairingText, phoneAllow, phoneDeny, phoneConnected, phones, phonesNone, phoneRemove, phoneOpenLauncher, phoneServerFailed, phoneConnecting, phoneNone, phoneConnectedDetail, phoneRemoveOnline, phoneBrowserName, phoneBrowserGeneric, phonesConnectedCount, phonePlayer, phoneWaiting
        case madeBy, builtOn
        case updateChoiceText, updateAndPlay, updateAndPlayDetail, playNow, playNowDetail
        case discordPresence, discordPresenceDetail, gameMusic, gameMusicDetail, checkUpdates, checkUpdatesDetail, screenshots, screenshotsNone, backUpSaves, backUpSavesDetail, lastBackup, restoreSaves, restoreSavesDetail, savesBackedUp, savesRestored, backupFailed, closeGameFirst, launcherUpdateAvailable, launcherUpToDate, updateCheckFailed, checkForUpdatesNow, checkForUpdatesDetail, checkingUpdates, lastChecked, updateTo, updateDetail, updateDownloading, whatsNew, updateFailed, updateCloseGame, updateNotWritable
        case advanced, advancedDetail, advancedTitle, makeReport, makeReportDetail, screenshotsFolder, showScreenshots, screenshotsHint, sectionSticks, leftDeadzone, rightDeadzone, deadzoneDetail, sectionMouse, mouseSensitivity, mouseSensitivityDetail, mouseVertical, mouseVerticalDetail, mouseCurve, mouseCurveDetail, mouseMinimum, mouseMinimumDetail, mouseMaxSpeed, mouseMaxSpeedDetail, mouseSmoothing, mouseSmoothingDetail, mouseDecay, mouseDecayDetail, sectionKeyboard, stickModifierScale, stickModifierScaleDetail, keyboardRamp, keyboardRampDetail, triggerRamp, triggerRampDetail, sectionGraphics, shaderCache, shaderCacheDetail, sectionRelinker, relinkerTraceImports, relinkerTraceImportsDetail, relinkerFlagUnavailable, relinkerFlagUnavailableDetail, relinkerCustomOptions, relinkerCustomOptionsDetail, sectionLaunch, launchOptions, launchOptionsDetail, customOptionsWarning, optionsNotSaved, optionsQuoteOpen, relinkerOptionLauncher, relinkerOptionBreaks, relinkerOptionSwitch, relinkerOptionUnknown, relinkerOptionValue, relinkerOptionPositional, sectionShare, exportSettings, exportSettingsDetail, importSettings, importSettingsDetail, resetAdvanced, reportSaved, reportFailed, settingsExported, settingsImported, settingsImportedOther, settingsFileFailed, stickModifier, diagnosisMissingModule, diagnosisUnsupported, diagnosisGpuLost, diagnosisOutOfMemory, diagnosisEngineError, diagnosisCrashed, trophyEarned
        case updateChannel, channelStable, channelNightly, channelNightlyShort, updateChannelStableDetail, updateChannelNightlyDetail, updateChannelStays
        case profilePicture, profilePictureDetail, profilePictureNone, profilePictureRemove, profilePictureUpload, profilePictureUploadDetail, profilePictureFromTogether, profilePictureFromTogetherDetail
        case profilePictureUploaded, profilePictureUploadFailed = "privatePictureFailed", profilePictureSaved, profilePictureUnreadable, profilePictureTooSmall, profilePictureDownloadFailed, profilePictureRemoved
        case cropTitle, cropZoom, cropHint, cropSave
        case accentBlue, accentMint, accentCoral, accentViolet, accentGold, accentWhite, accentIce
    }
}
