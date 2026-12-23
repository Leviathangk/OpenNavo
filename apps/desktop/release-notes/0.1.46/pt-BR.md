## Melhorias

- O Gerenciador de iPhone agora lê fotos, arquivos compartilhados de apps e logs de falha pelo serviço de arquivos nativo do dispositivo (com ferramentas auxiliares como fallback), reduzindo execuções repetidas de processos auxiliares e varreduras USB duplicadas. A varredura de fotos e o carregamento de pastas compartilhadas exibem mensagens de progresso dedicadas, e Arquivos compartilhados só é carregado ao abrir a aba.
- A limpeza mantém uma única varredura profunda em andamento, desativa Limpar e Verificar novamente durante a varredura, para de tentar novamente automaticamente após uma falha e atualiza o plano de limpeza depois da execução. O diálogo de confirmação foca Cancelar primeiro e não pode ser fechado enquanto a solicitação de limpeza está sendo enviada.
- As janelas de confirmação para solicitações de apps de IA, links da web e ações destrutivas agora abrem centralizadas na tela da janela principal e acima de apps em tela cheia; o botão Permitir só é ativado depois que a janela é exibida e recebe foco.
- O histórico de versões agora identifica releases obtidas da API de lançamentos oficial de um app.

## Correções

- As visualizações de fotos e vídeos agora verificam se os arquivos baixados são mídia real, executam os utilitários de visualização do macOS em um sandbox restrito e ajustam os tempos de transferência para arquivos grandes em Wi‑Fi ou USB 2.0 mais lentos.
- Pastas compartilhadas não aparecem mais como vazias durante o carregamento; pares de Live Photo e arquivos associados são preservados quando a consulta de um arquivo falha, e pastas ilegíveis ou transferências interrompidas exibem um erro em vez de gerar uma lista de limpeza incompleta.
- Endereços de espelhos personalizados agora exigem HTTPS. Na atualização, entradas HTTP antigas são removidas e um espelho ativo inseguro volta ao oficial; a instalação do Homebrew agora tenta primeiro o instalador oficial e só usa o espelho configurado como fallback se falhar.
- O arquivamento de logs de falha agora prefere o serviço nativo do dispositivo (com fallback para ferramenta auxiliar), evita copiar novamente logs já arquivados e não altera os logs no dispositivo.
- Permissões amplas de caminhos de arquivo foram removidas da janela principal, e janelas auxiliares temporárias foram excluídas da restauração salva de posição e tamanho.
