; What Tauri's installer does not know: the agent lives in a small Linux of its own (WSL), whose disk
; stays when the program's files are gone, and nothing else on the computer can take it away. So the
; program does it before it goes itself: `--uninstall` stops the agent and its engine, `--delete-data`
; also removes the engine with everything in it, the agent's sign-in too. It shows no window and ends
; with 0 only when all of it is done.

; The languages of `tauri.windows.conf.json` by their numbers: Tauri includes this file before their
; names are known. English stays first, any other language of Windows gets it.
LangString agentLeaves 1033 "Stopping the agent. This can take a few minutes."
LangString agentLeaves 1031 "Der Agent wird beendet. Das kann einige Minuten dauern."
LangString agentLeaves 1034 "Deteniendo el agente. Puede tardar unos minutos."
LangString agentLeaves 1036 "Arrêt de l’agent en cours. Cela peut prendre quelques minutes."
LangString agentLeaves 1046 "Parando o agente. Isso pode levar alguns minutos."
LangString agentLeaves 1049 "Останавливаем агента. Это может занять несколько минут."
LangString agentLeaves 2052 "正在停止智能体，可能需要几分钟。"

LangString agentStays 1033 "SellerClaw could not stop or remove its agent. Try again?$\n$\nIf you choose No, the program is removed anyway, and parts of the agent may stay on this computer. To remove them, install SellerClaw again and uninstall it with “$(deleteAppData)”."
LangString agentStays 1031 "SellerClaw konnte seinen Agenten nicht beenden oder entfernen. Noch einmal versuchen?$\n$\nBei „Nein“ wird das Programm trotzdem entfernt, und Teile des Agenten bleiben möglicherweise auf diesem Computer. Um sie zu entfernen, installiere SellerClaw noch einmal und deinstalliere es mit „$(deleteAppData)“."
LangString agentStays 1034 "SellerClaw no ha podido detener o quitar su agente. ¿Volver a intentarlo?$\n$\nSi eliges «No», el programa se quita de todos modos y puede que partes del agente se queden en este ordenador. Para quitarlas, instala SellerClaw otra vez y desinstálalo con «$(deleteAppData)»."
LangString agentStays 1036 "SellerClaw n’a pas pu arrêter ou supprimer son agent. Réessayer ?$\n$\nSi vous choisissez « Non », le programme est supprimé quand même, et des parties de l’agent peuvent rester sur cet ordinateur. Pour les supprimer, réinstallez SellerClaw, puis désinstallez-le avec « $(deleteAppData) »."
LangString agentStays 1046 "O SellerClaw não conseguiu parar ou remover o agente. Tentar de novo?$\n$\nSe você escolher “Não”, o programa será removido mesmo assim, e partes do agente podem ficar neste computador. Para removê-las, instale o SellerClaw de novo e desinstale-o com “$(deleteAppData)”."
LangString agentStays 1049 "SellerClaw не смог остановить или удалить агента. Попробовать ещё раз?$\n$\nЕсли выбрать «Нет», программа всё равно будет удалена, а части агента могут остаться на этом компьютере. Чтобы убрать их, установите SellerClaw снова и удалите его с отметкой «$(deleteAppData)»."
LangString agentStays 2052 "SellerClaw 无法停止或移除智能体。要重试吗？$\n$\n如果选择“否”，程序仍会被移除，但智能体的部分内容可能会留在这台电脑上。要清除它们，请重新安装 SellerClaw，然后在卸载时勾选“$(deleteAppData)”。"

!macro NSIS_HOOK_PREUNINSTALL
  ; During an update the agent keeps everything for the new version.
  ${If} $UpdateMode <> 1
    ; A running program would keep the agent working. Its engine stops by itself when it is closed.
    !insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"
    StrCpy $1 "--uninstall"
    ${If} $DeleteAppDataCheckboxState = 1
      StrCpy $1 "--uninstall --delete-data"
    ${EndIf}
    ${Do}
      DetailPrint "$(agentLeaves)"
      SetDetailsPrint listonly
      ClearErrors
      ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" $1' $0
      ${If} ${Errors} ; It did not even start.
        StrCpy $0 1
      ${EndIf}
      SetDetailsPrint lastused
      ${If} $0 = 0
      ${OrIf} $PassiveMode = 1
        ${ExitDo}
      ${EndIf}
      ; Nobody is there to answer a silent uninstaller, and it was told to remove the program.
      ${IfCmd} MessageBox MB_YESNO|MB_ICONEXCLAMATION "$(agentStays)" /SD IDNO IDNO ${||} ${ExitDo} ${|}
    ${Loop}
  ${EndIf}
!macroend
